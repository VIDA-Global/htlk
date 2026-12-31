use super::*;

async fn statement_count(store: &Store) -> u64 {
    store
        .connection
        .read(|db| Ok::<_, StoreError>(db.postgres().unwrap().statements_issued()))
        .await
        .unwrap()
}

// The grouping limits bound work per statement, not what may be committed.
// Crossing either limit should require more statements while still publishing
// both journal events and the last checkpoint in one commit.
async fn grouped_publication(store: &Store, name: &str, count: usize, bytes: usize) -> u64 {
    let run = seed(name);
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "owner".into(), 20, 100)
        .await
        .unwrap();
    let sequence = store.run_header(&run.run_id).await.unwrap().sequence;
    let mut writes: Vec<_> = (0..count)
        .map(|i| write(&format!("key-{i:03}"), None, 1))
        .collect();
    // All keys are seven bytes, small integers take one byte, and the
    // final byte string uses a five-byte CBOR header.
    let last = writes.last_mut().unwrap();
    last.payload = Value::Bytes(vec![1; bytes - 8 * count - 4]);
    let expected = last.clone();
    let tail = writes.split_off(count / 2);
    let batch = PureBatch {
        sequence,
        observed: 21,
        deadline: 80,
        blobs: vec![],
        steps: vec![
            transition("first", writes, 21),
            transition("last", tail, 21),
        ],
    };
    let initial = statement_count(store).await;
    let before = store.publication_metrics();
    assert_eq!(
        store.commit_pure_batch(&lease, batch).await.unwrap(),
        sequence + 2
    );
    let after = store.publication_metrics();
    let issued = statement_count(store).await - initial;
    assert_eq!(after.commits - before.commits, 1);
    let snapshot = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    assert_eq!(
        store
            .inspection_record(&snapshot, &expected.key)
            .await
            .unwrap()
            .payload,
        expected.payload
    );
    assert_eq!(
        store.journal(&run.run_id, sequence, 2).await.unwrap().len(),
        2
    );
    issued
}

async fn checkpoint_group_limits(store: &Store) {
    let limit = 2 * 1024 * 1024;
    // Prime the shared small integer payload before comparing statement counts.
    grouped_publication(store, "prime", 2, limit / 4).await;
    let small = grouped_publication(store, "small", 2, limit / 2).await;
    let exact = grouped_publication(store, "exact", 2, limit).await;
    let over = grouped_publication(store, "over", 2, limit + 1).await;
    assert_eq!(small, exact);
    assert!(exact < over, "{exact} vs {over}");
    let full = grouped_publication(store, "full", 256, limit / 2).await;
    let split = grouped_publication(store, "split", 257, limit / 2).await;
    // The wide group needs three extra 64-key projection chunks. One
    // more checkpoint adds both a projection chunk and another head group.
    assert_eq!(full, small + 3);
    assert!(split > full + 1);
}

async fn reject_conflicting_payload(store: &Store, lease: &RunLease, batch: PureBatch) {
    let before = store.run_header(lease.run_id()).await.unwrap();
    let position = store.inspection_position().await.unwrap();
    let write = &batch.steps[1].writes[0];
    let bytes = cbor::encode(&write.payload, &Limits::default()).unwrap();
    let digest = htlk_executable::digest::hash_bytes(&bytes).to_string();
    let replace = async |payload: Vec<u8>| {
        let key = digest.clone();
        let changed = store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE checkpoint_payloads SET payload=?2 WHERE payload_digest=?1",
                    params![key, payload],
                )
            })
            .await
            .unwrap();
        assert_eq!(changed, 1);
    };
    replace(vec![0]).await;
    assert_eq!(
        store.commit_pure_batch(lease, batch).await,
        Err(StoreError::Corrupt)
    );
    assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
    assert_eq!(store.inspection_position().await.unwrap(), position);
    replace(bytes).await;
}

async fn checkpoint_groups(store: &Store) {
    let run = seed("bulk-checkpoints");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "owner".into(), 20, 100)
        .await
        .unwrap();
    let before = store.run_header(&run.run_id).await.unwrap().sequence;
    let proposal = |seq, expected, closed| {
        let mut state = write("repeated\0é", expected, 21);
        state.key.family = RecordFamily::Guard;
        state.final_record = closed;
        let mut second = state.clone();
        second.expected_revision = Some(expected.unwrap_or(0) + 1);
        second.payload = Value::Integer(42);
        let mut sibling = write(&format!("sibling-{seq}"), None, 21);
        sibling.key.family = RecordFamily::Guard;
        PureBatch {
            sequence: seq,
            observed: 21,
            deadline: 80,
            blobs: vec![],
            steps: vec![
                transition(&format!("first-{seq}"), vec![state, sibling], 21),
                transition(&format!("last-{seq}"), vec![second], 21),
            ],
        }
    };
    let end = store
        .commit_pure_batch(&lease, proposal(before, None, false))
        .await
        .unwrap();
    assert_eq!(end, before + 2);
    reject_conflicting_payload(store, &lease, proposal(end, Some(2), false)).await;
    assert_eq!(
        store
            .commit_pure_batch(&lease, proposal(end, Some(1), false))
            .await,
        Err(StoreError::Conflict)
    );
    assert_eq!(
        store
            .commit_pure_batch(&lease, proposal(end, Some(2), true))
            .await,
        Err(StoreError::Terminal)
    );
    assert_eq!(store.run_header(&run.run_id).await.unwrap().sequence, end);
    let next = store
        .commit_pure_batch(&lease, proposal(end, Some(2), false))
        .await
        .unwrap();
    assert_eq!(next, end + 2);
    let key = RecordKey {
        family: RecordFamily::Guard,
        id: "repeated\0é".into(),
    };
    let head = store.record(&run.run_id, &key).await.unwrap();
    assert_eq!((head.revision, head.payload), (4, Value::Integer(42)));
    assert_eq!(
        store.journal(&run.run_id, before, 10).await.unwrap().len(),
        4
    );
}

async fn postgres_projection_batches(store: &Store) {
    let run = seed("bulk-projection");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "owner".into(), 20, 100)
        .await
        .unwrap();
    let existing = "key-032\0é";
    store
        .commit(
            &lease,
            transition("initial-key", vec![write(existing, None, 1)], 21),
        )
        .await
        .unwrap();
    let pinned = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    let mut ids: Vec<_> = (0..130).map(|n| format!("key-{n:03}")).collect();
    ids[32] = existing.into();
    let writes = ids
        .iter()
        .rev()
        .map(|id| write(id, (id == existing).then_some(1), 2))
        .collect();
    let offer = store.publication_metrics();
    store
        .commit(&lease, transition("wide-projection", writes, 22))
        .await
        .unwrap();
    let measured = store.publication_metrics();
    assert_eq!(measured.commits - offer.commits, 1);
    assert!(measured.statements - offer.statements < 20);
    let now = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    assert_eq!(now.position().number(), pinned.position().number() + 1);
    assert_eq!(
        store
            .inspection_record(&pinned, &write(existing, None, 0).key)
            .await
            .unwrap()
            .payload,
        Value::Integer(1)
    );
    assert_eq!(
        store
            .inspection_record(&pinned, &write(&ids[129], None, 0).key)
            .await,
        Err(StoreError::Missing)
    );
    check_pins(store, &pinned, &now, existing).await;
    check_changes(store, &run, &pinned, &now, &ids).await;
}

async fn check_pins(
    store: &Store,
    pinned: &InspectionSnapshot,
    now: &InspectionSnapshot,
    existing: &str,
) {
    // The authorization pin must be checked even when no record exists.
    let mut foreign = pinned.clone();
    foreign.position.namespace = "not-this-store".into();
    let mut future = now.clone();
    future.position.position += 1;
    for snap in [&foreign, &future] {
        for id in [existing, "never-published"] {
            assert_eq!(
                store.inspection_record(snap, &write(id, None, 0).key).await,
                Err(StoreError::Invalid)
            );
        }
    }
    // Each pin must keep selecting its own revision after repeated checkouts.
    let key = write(existing, None, 0).key;
    for _ in 0..8 {
        let old = store.inspection_record(pinned, &key).await.unwrap();
        let new = store.inspection_record(now, &key).await.unwrap();
        assert_eq!((old.revision, new.revision), (1, 2));
        assert_eq!(new.payload, Value::Integer(2));
    }
}

async fn check_changes(
    store: &Store,
    run: &RunSeed,
    pinned: &InspectionSnapshot,
    now: &InspectionSnapshot,
    ids: &[String],
) {
    let mut cursor = store
        .inspection_changes(0, Some(pinned.position()), 100)
        .await
        .unwrap()
        .last()
        .unwrap()
        .cursor;
    let mut projected = Vec::new();
    let mut headers = 0;
    loop {
        let page = store
            .inspection_changes(cursor, Some(now.position()), 17)
            .await
            .unwrap();
        if page.is_empty() {
            break;
        }
        for change in page {
            assert!(change.cursor > cursor);
            cursor = change.cursor;
            assert_eq!(change.position, *now.position());
            assert_eq!(change.sequence, now.header().sequence);
            assert_eq!(change.run_id, run.run_id);
            match change.key {
                None => {
                    assert!(projected.is_empty());
                    headers += 1;
                },
                Some(key) => projected.push(key.id),
            }
        }
    }
    assert_eq!(headers, 1);
    assert_eq!(projected, ids);
}

async fn uncertain_commit(store: &Store, settings: &PostgresConfig) {
    let uncertain_run = seed("pure-commit-unknown");
    store.create_run(uncertain_run.clone()).await.unwrap();
    let lease = store
        .acquire(&uncertain_run.run_id, "owner".into(), 20, 100)
        .await
        .unwrap();
    let seq = store
        .run_header(&uncertain_run.run_id)
        .await
        .unwrap()
        .sequence;
    let proxy = commit_proxy::CommitProxy::start();
    let mut proxied = PostgresConfig::new(proxy.connection());
    proxied.schema.clone_from(&settings.schema);
    let uncertain = PostgresStore::open(proxied, StoreConfig::default())
        .await
        .unwrap();
    let first = || transition("lost-first", vec![write("value", None, 1)], 21);
    let second = || transition("lost-second", vec![write("value", Some(1), 2)], 21);
    proxy.arm();
    assert_eq!(
        uncertain
            .commit_pure_batch(
                &lease,
                PureBatch {
                    sequence: seq,
                    observed: 21,
                    deadline: 80,
                    steps: vec![first(), second()],
                    blobs: vec![]
                }
            )
            .await,
        Err(StoreError::CommitUnknown)
    );
    assert!(proxy.observed_commit());
    uncertain.close().await.unwrap();
    assert_eq!(
        store.commit(&lease, first()).await.unwrap().sequence,
        seq + 1
    );
    assert_eq!(
        store.commit(&lease, second()).await.unwrap().sequence,
        seq + 2
    );
    assert_eq!(
        store
            .journal(&uncertain_run.run_id, seq, 10)
            .await
            .unwrap()
            .len(),
        2
    );
}

async fn rollback(store: &Store) {
    let run = seed("rollback");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "owner".into(), 0, 100)
        .await
        .unwrap();
    let original = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    store.connection.call(|db| db.execute_batch("CREATE FUNCTION reject_inspection() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected projection failure'; END $$; CREATE TRIGGER reject_projection BEFORE INSERT ON inspection_changes FOR EACH ROW WHEN (new.record_number IS NOT NULL) EXECUTE FUNCTION reject_inspection()")).await.unwrap();
    let before_failed_publication = store.publication_metrics();
    assert_eq!(
        store
            .commit(&lease, transition("failed", vec![write("a", None, 1)], 1))
            .await,
        Err(StoreError::Database)
    );
    assert_eq!(store.publication_metrics(), before_failed_publication);
    assert_eq!(
        store
            .open_inspection_snapshot(&run.run_id, None)
            .await
            .unwrap(),
        original
    );
    assert_eq!(
        store.inspection_position().await.unwrap(),
        *original.position()
    );
    assert_eq!(
        store.record(&run.run_id, &write("a", None, 0).key).await,
        Err(StoreError::Missing)
    );
    store.connection.call(|db| db.execute_batch("DROP TRIGGER reject_projection ON inspection_changes; DROP FUNCTION reject_inspection()")).await.unwrap();
    savepoints(store, run, lease, original).await;
}

async fn savepoints(
    store: &Store,
    run: RunSeed,
    batch_lease: RunLease,
    original: InspectionSnapshot,
) {
    let prior = store.inspection_position().await.unwrap();
    store
        .connection
        .call(move |db| -> Result<(), StoreError> {
            // Rolled-back and released domain savepoints all belong to this one
            // physical PostgreSQL commit, never separate historical positions.
            for (command, id, revision, value, commit) in [
                ("discard", "discard", None, 0, false),
                ("one", "a", None, 1, true),
                ("two", "a", Some(1), 2, true),
            ] {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                transitions::PreparedTransition::new(
                    &batch_lease,
                    transition(command, vec![write(id, revision, value)], 1),
                    &Limits::default(),
                )?
                .apply(&tx, &batch_lease, &Limits::default())?;
                if commit {
                    tx.commit()?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    let batched = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    assert_eq!(batched.position().number(), prior.number() + 1);
    assert_eq!(batched.header().sequence, original.header().sequence + 2);
    assert_eq!(
        store
            .inspection_record(&batched, &write("a", None, 0).key)
            .await
            .unwrap()
            .payload,
        Value::Integer(2)
    );
    assert_eq!(
        store
            .inspection_record(&batched, &write("discard", None, 0).key)
            .await,
        Err(StoreError::Missing)
    );
    let batch_changes = store
        .inspection_changes(0, Some(batched.position()), 100)
        .await
        .unwrap();
    assert!(
        batch_changes
            .iter()
            .filter(|c| c.position == *batched.position())
            .all(|c| c.sequence == batched.header().sequence)
    );
}

#[test]
fn postgres_historical_storage_contract() {
    let url = std::env::var("HTLK_TEST_POSTGRES_URL")
        .expect("postgres tests require HTLK_TEST_POSTGRES_URL");
    let mut settings = PostgresConfig::new(url.clone());
    settings.schema = format!(
        "htlk_inspection_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let schemas = actix::System::new().block_on(async {
        let store = PostgresStore::initialize(settings.clone(), StoreConfig::default())
            .await
            .unwrap();
        frozen_contract(&store).await;
        batch_abort_contract(&store).await;
        postgres_projection_batches(&store).await;
        checkpoint_groups(&store).await;
        checkpoint_group_limits(&store).await;
        uncertain_commit(&store, &settings).await;
        rollback(&store).await;
        let before = store.inspection_position().await.unwrap();
        store.clone().close().await.unwrap();
        let reopened = PostgresStore::open(settings.clone(), StoreConfig::default())
            .await
            .unwrap();
        assert_eq!(reopened.inspection_position().await.unwrap(), before);
        reopened.close().await.unwrap();
        #[allow(unused_mut)]
        let mut schemas = vec![settings.schema.clone()];
        #[cfg(feature = "sqlite")]
        {
            settings.schema.push_str("_expiry");
            let store = PostgresStore::initialize(settings.clone(), StoreConfig::default())
                .await
                .unwrap();
            initialization_and_expiry(&store).await;
            store.close().await.unwrap();
            schemas.push(settings.schema);
        }
        schemas
    });
    cleanup(&url, schemas);
}

fn cleanup(url: &str, schemas: Vec<String>) {
    let mut client = ::postgres::Client::connect(url, ::postgres::NoTls).unwrap();
    for schema in schemas {
        client
            .batch_execute(&format!("UPDATE \"{schema}\".htlk_metadata SET version=1"))
            .unwrap();
        let mut obsolete = PostgresConfig::new(url.to_owned());
        obsolete.schema = schema.clone();
        actix::System::new().block_on(async {
            assert!(matches!(
                PostgresStore::open(obsolete.clone(), StoreConfig::default()).await,
                Err(StoreError::Schema)
            ));
            assert!(matches!(
                PostgresStore::initialize(obsolete, StoreConfig::default()).await,
                Err(StoreError::Schema)
            ));
        });
        assert_eq!(
            client
                .query_one(
                    &format!("SELECT version FROM \"{schema}\".htlk_metadata"),
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            1
        );
        client
            .batch_execute(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
            .unwrap();
    }
}
