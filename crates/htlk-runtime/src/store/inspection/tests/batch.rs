use super::*;

pub(super) async fn batch_abort_contract(store: &Store) {
    let run = seed("batch-abort");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "owner".into(), 10, 100)
        .await
        .unwrap();
    let before = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    let seq = before.header().sequence;
    let pending = store.pending_outbox(100).await.unwrap();
    let key = write("candidate", None, 1).key;
    reject_batches(store, &lease, seq).await;
    assert_eq!(
        store
            .open_inspection_snapshot(&run.run_id, None)
            .await
            .unwrap(),
        before
    );
    assert!(
        store
            .journal(&run.run_id, seq, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.record(&run.run_id, &key).await,
        Err(StoreError::Missing)
    );
    assert_eq!(store.pending_outbox(100).await.unwrap(), pending);
    commit_batch(store, &lease, seq).await;
    let after = check_publication(store, run, &before, &key).await;
    check_receipts(store, &lease, seq).await;
    check_notices(store, &lease, seq, pending, &after).await;
    check_wide_batch(store, &lease, seq + 2).await;
}

async fn check_wide_batch(store: &Store, lease: &RunLease, seq: i64) {
    let make = |count| PureBatch {
        sequence: seq,
        observed: 12,
        deadline: 50,
        steps: (0..count)
            .map(|n| {
                let id = format!("wide-{n}");
                transition(&id, vec![write(&id, None, n)], 12)
            })
            .collect(),
        blobs: vec![],
    };
    let before = store.inspection_position().await.unwrap();
    assert_eq!(
        store
            .commit_metered_batch(lease, make(64), Some(std::time::Instant::now()))
            .await,
        Err(StoreError::Deadline(FailureCode::Budget))
    );
    assert_eq!(
        store.commit_pure_batch(lease, make(65)).await,
        Err(StoreError::Invalid)
    );
    assert_eq!(store.inspection_position().await.unwrap(), before);
    assert_eq!(store.commit_pure_batch(lease, make(64)).await, Ok(seq + 64));
    assert_eq!(
        store.inspection_position().await.unwrap().number(),
        before.number() + 1
    );
    let events = store.journal(lease.run_id(), seq, 100).await.unwrap();
    assert_eq!(events.len(), 64);
    for (n, event) in events.iter().enumerate() {
        assert_eq!(event.command_id, Some(format!("wide-{n}")));
    }
    let notices = store.pending_outbox(100).await.unwrap();
    assert_eq!(notices.len(), 64);
    for (n, notice) in notices.iter().enumerate().rev() {
        assert_eq!(notice.sequence, seq + i64::try_from(n).unwrap() + 1);
        store.acknowledge(notice).await.unwrap();
        store.acknowledge(notice).await.unwrap();
    }
    assert!(store.pending_outbox(100).await.unwrap().is_empty());
}

fn first() -> Transition {
    transition("first", vec![write("candidate", None, 1)], 11)
}

fn second(expected: i64) -> Transition {
    transition("second", vec![write("candidate", Some(expected), 2)], 11)
}

async fn reject_batches(store: &Store, lease: &RunLease, seq: i64) {
    assert_eq!(
        store
            .commit_pure_batch(
                lease,
                PureBatch {
                    sequence: seq,
                    observed: 11,
                    deadline: 50,
                    steps: vec![first(), second(2)],
                    blobs: vec![]
                }
            )
            .await,
        Err(StoreError::Conflict)
    );
    assert_eq!(
        store
            .commit_pure_batch(
                lease,
                PureBatch {
                    sequence: seq,
                    observed: 50,
                    deadline: 50,
                    steps: vec![first(), second(1)],
                    blobs: vec![]
                }
            )
            .await,
        Err(StoreError::Deadline(FailureCode::Timeout))
    );
}

async fn commit_batch(store: &Store, lease: &RunLease, seq: i64) {
    assert_eq!(
        store
            .commit_pure_batch(
                lease,
                PureBatch {
                    sequence: seq,
                    observed: 11,
                    deadline: 50,
                    steps: vec![first(), first()],
                    blobs: vec![]
                }
            )
            .await,
        Err(StoreError::Conflict)
    );
    assert_eq!(
        store
            .commit_pure_batch(
                lease,
                PureBatch {
                    sequence: seq,
                    observed: 11,
                    deadline: 50,
                    steps: vec![first(), second(1)],
                    blobs: vec![]
                }
            )
            .await
            .unwrap(),
        seq + 2
    );
}

async fn check_publication(
    store: &Store,
    run: RunSeed,
    before: &InspectionSnapshot,
    key: &RecordKey,
) -> InspectionSnapshot {
    let seq = before.header().sequence;
    let after = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    assert_eq!(after.position().number(), before.position().number() + 1);
    assert_eq!(after.header().sequence, seq + 2);
    assert_eq!(
        store.inspection_record(before, key).await,
        Err(StoreError::Missing)
    );
    let journal = store.journal(&run.run_id, seq, 10).await.unwrap();
    assert_eq!(
        journal
            .iter()
            .map(|event| event.command_id.as_deref())
            .collect::<Vec<_>>(),
        [Some("first"), Some("second")]
    );
    let changes = store
        .inspection_changes(0, Some(after.position()), 20)
        .await
        .unwrap();
    let published: Vec<_> = changes
        .iter()
        .filter(|change| change.position == *after.position())
        .collect();
    assert_eq!(published.len(), 2, "one header and one final record change");
    assert!(published.iter().all(|change| change.sequence == seq + 2));
    assert_eq!(
        store.inspection_record(&after, key).await.unwrap().payload,
        Value::Integer(2)
    );
    let counts = store.connection.read(move |db| db.query_row("SELECT (SELECT count(*) FROM inspection_record_keys WHERE run_id=?1),(SELECT count(*) FROM inspection_changes v JOIN inspection_record_keys k USING(record_number) WHERE k.run_id=?1)", [run.run_id.as_str()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))).await.unwrap();
    assert_eq!(counts, (1, 1));
    after
}

async fn check_receipts(store: &Store, lease: &RunLease, seq: i64) {
    let run = lease.run_id().clone();
    let receipt_rows = store.connection.read(move |db| db.query_row("SELECT (SELECT count(*) FROM commands WHERE run_id=?1),(SELECT count(*) FROM journal WHERE pure_receipt=1 AND run_id=?1)", [run.as_str()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))).await.unwrap();
    assert_eq!(receipt_rows, (0, 2));
    assert_eq!(
        store.commit(lease, first()).await.unwrap().sequence,
        seq + 1
    );
    assert_eq!(
        store.commit(lease, second(1)).await.unwrap().sequence,
        seq + 2
    );
    assert_eq!(
        store.commit(lease, second(2)).await,
        Err(StoreError::IdempotencyConflict)
    );
}

async fn check_notices(
    store: &Store,
    lease: &RunLease,
    seq: i64,
    pending: Vec<OutboxNotice>,
    after: &InspectionSnapshot,
) {
    let notices: Vec<_> = store
        .pending_outbox(100)
        .await
        .unwrap()
        .into_iter()
        .filter(|notice| notice.sequence > seq && notice.run_id == *lease.run_id())
        .collect();
    assert_eq!(
        notices
            .iter()
            .map(|notice| notice.sequence)
            .collect::<Vec<_>>(),
        [seq + 1, seq + 2]
    );
    let run = lease.run_id().clone();
    assert_eq!(
        store
            .connection
            .read(move |db| db.query_row(
                "SELECT count(*) FROM outbox WHERE run_id=?1 AND span=2 AND pending=3",
                [run.as_str()],
                |row| row.get::<_, i64>(0)
            ))
            .await
            .unwrap(),
        1
    );
    acknowledge(store, pending, &notices, after).await;
}

async fn acknowledge(
    store: &Store,
    pending: Vec<OutboxNotice>,
    notices: &[OutboxNotice],
    after: &InspectionSnapshot,
) {
    for notice in pending {
        store.acknowledge(&notice).await.unwrap();
    }
    assert_eq!(
        store.pending_outbox(1).await.unwrap(),
        vec![notices[0].clone()]
    );
    store.acknowledge(&notices[1]).await.unwrap();
    store.acknowledge(&notices[1]).await.unwrap();
    assert!(
        store
            .pending_outbox(100)
            .await
            .unwrap()
            .contains(&notices[0])
    );
    assert!(
        !store
            .pending_outbox(100)
            .await
            .unwrap()
            .contains(&notices[1])
    );
    assert_eq!(
        store.inspection_position().await.unwrap(),
        *after.position()
    );
    store.acknowledge(&notices[0]).await.unwrap();
    store.acknowledge(&notices[1]).await.unwrap();
    assert!(store.pending_outbox(100).await.unwrap().is_empty());
    let mut unknown = notices[1].clone();
    unknown.sequence += 1;
    assert_eq!(store.acknowledge(&unknown).await, Err(StoreError::Missing));
}

#[cfg(feature = "sqlite")]
#[actix::test]
async fn batch_writes_one_run_header_and_rolls_back_on_outbox_failure() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let run = seed("batch-writes");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "owner".into(), 10, 100)
        .await
        .unwrap();
    let before = store.run_header(&run.run_id).await.unwrap();
    check_rollback_and_retry(&store, &lease, &before).await;
    check_updates(&store, before.sequence).await;
    assert_eq!(
        store.run_header(&run.run_id).await.unwrap().status,
        RunStatus::Succeeded
    );
}

#[cfg(feature = "sqlite")]
#[actix::test]
async fn terminal_publication_requires_a_matching_final_root_and_no_later_decision() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let run = seed("batch-root");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "owner".into(), 10, 100)
        .await
        .unwrap();
    let header = store.run_header(&run.run_id).await.unwrap();
    let position = store.inspection_position().await.unwrap();
    for case in ["status", "root", "pending", "family", "trailing", "cancel"] {
        let mut steps = terminal_batch(&header);
        let root = &mut steps[1].writes[1];
        match case {
            "status" => steps[1].next_status = Some(RunStatus::Failed),
            "root" => root.key.id = seed("other").root_scope.to_string(),
            "pending" => root.final_record = false,
            "family" => root.key.family = RecordFamily::Usage,
            "trailing" => steps.push(first()),
            "cancel" => steps[1].next_status = Some(RunStatus::Cancelled),
            _ => unreachable!(),
        }
        let batch = PureBatch {
            sequence: header.sequence,
            observed: 11,
            deadline: 50,
            steps,
            blobs: vec![],
        };
        assert_eq!(
            store.commit_pure_batch(&lease, batch).await,
            Err(StoreError::Invalid),
            "{case}"
        );
        assert_eq!(store.run_header(&run.run_id).await.unwrap(), header);
        assert_eq!(store.inspection_position().await.unwrap(), position);
    }
}

#[cfg(feature = "sqlite")]
fn terminal_batch(before: &RunHeader) -> Vec<Transition> {
    let mut end = transition("second", vec![write("key", Some(1), 2)], 11);
    end.writes.push(RecordWrite {
        key: RecordKey {
            family: RecordFamily::Scope,
            id: before.root_scope.to_string(),
        },
        expected_revision: None,
        final_record: true,
        payload: Value::Map(
            cbor::Map::try_from_entries([("status".into(), Value::Text("succeeded".into()))])
                .unwrap(),
        ),
    });
    end.next_status = Some(RunStatus::Succeeded);
    vec![transition("first", vec![write("key", None, 1)], 11), end]
}

#[cfg(feature = "sqlite")]
async fn check_rollback_and_retry(store: &Store, lease: &RunLease, before: &RunHeader) {
    let batch = || terminal_batch(before);
    store.connection.call(|db| db.execute_batch("CREATE TABLE header_writes (sequence INTEGER); CREATE TRIGGER count_run_updates AFTER UPDATE ON runs BEGIN INSERT INTO header_writes VALUES(new.sequence); END; CREATE TRIGGER reject_second_notice BEFORE INSERT ON outbox WHEN new.sequence=4 BEGIN SELECT RAISE(ABORT,'reject outbox'); END;")).await.unwrap();
    assert_eq!(
        store
            .commit_pure_batch(
                lease,
                PureBatch {
                    sequence: before.sequence,
                    observed: 11,
                    deadline: 50,
                    steps: batch(),
                    blobs: vec![]
                }
            )
            .await,
        Err(StoreError::Database)
    );
    assert_eq!(&store.run_header(lease.run_id()).await.unwrap(), before);
    assert!(
        store
            .journal(lease.run_id(), before.sequence, 10)
            .await
            .unwrap()
            .is_empty()
    );
    store
        .connection
        .call(|db| db.execute_batch("DROP TRIGGER reject_second_notice"))
        .await
        .unwrap();
    assert_eq!(
        store
            .commit_pure_batch(
                lease,
                PureBatch {
                    sequence: before.sequence,
                    observed: 11,
                    deadline: 50,
                    steps: batch(),
                    blobs: vec![]
                }
            )
            .await
            .unwrap(),
        before.sequence + 2
    );
}

#[cfg(feature = "sqlite")]
async fn check_updates(store: &Store, sequence: i64) {
    let updates = store
        .connection
        .read(|db| {
            db.query_row(
                "SELECT count(*),max(sequence) FROM header_writes",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
        })
        .await
        .unwrap();
    assert_eq!(updates, (1, sequence + 2));
}
