use super::*;
mod callbacks;
mod checkpoints;
mod delivery;
mod ownership;
mod partitions;
mod provenance;
mod publication;
mod remote;
mod replay;
mod scheduling;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

struct TempDb(PathBuf);

impl TempDb {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "htlk-store-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        Self(directory)
    }

    fn path(&self) -> PathBuf {
        self.0.join("runtime.sqlite")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn seed(name: &str) -> RunSeed {
    let run_id = RunId::new(name.into(), &Limits::default()).unwrap();
    RunSeed {
        root_scope: ScopeInstanceId::root(&run_id, &Limits::default()).unwrap(),
        run_id,
        fingerprint: Digest::from_bytes([1; 32]),
        actor: "principal".into(),
        causation: "start-request".into(),
        timestamp_ms: 0,
    }
}

async fn counts(store: &SqliteStore) -> (i64, i64, i64) {
    store
        .connection
        .call(|db| -> Result<_, StoreError> {
            Ok((
                db.query_row("SELECT count(*) FROM runs", [], |r| r.get(0))?,
                db.query_row("SELECT count(*) FROM journal", [], |r| r.get(0))?,
                db.query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))?,
            ))
        })
        .await
        .unwrap()
}

fn write(id: &str, revision: Option<i64>, final_record: bool, value: i64) -> RecordWrite {
    RecordWrite {
        key: RecordKey {
            family: RecordFamily::Observation,
            id: id.into(),
        },
        expected_revision: revision,
        final_record,
        payload: Value::Integer(value),
    }
}

fn transition(command: &str, writes: Vec<RecordWrite>, time: i64) -> Transition {
    Transition {
        context: TransitionContext {
            command_id: command.into(),
            actor: "principal".into(),
            causation: "request".into(),
            timestamp_ms: time,
        },
        writes,
        next_status: None,
        root: None,
        expected_fingerprint: None,
    }
}

#[test]
fn atomic_records_terminal_outcome_and_duplicate_receipts_share_one_commit() {
    actix::System::new().block_on(async {
        let store = SqliteStore::in_memory(StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        store.create_run(run.clone()).await.unwrap();
        let lease = store
            .acquire(&run.run_id, "owner".into(), 0, 100)
            .await
            .unwrap();
        let mut proposed = transition(
            "accept",
            vec![
                write("node", None, true, 42),
                write("output", None, true, 7),
            ],
            1,
        );
        proposed.next_status = Some(RunStatus::Succeeded);
        let receipt = store.commit(&lease, proposed.clone()).await.unwrap();
        assert_eq!(receipt.sequence, 3);
        let mut duplicate = proposed.clone();
        duplicate.context.timestamp_ms = 2;
        assert_eq!(store.commit(&lease, duplicate).await.unwrap(), receipt);
        assert_eq!(counts(&store).await, (1, 3, 3));
        assert_eq!(
            store.run_header(&run.run_id).await.unwrap().status,
            RunStatus::Succeeded
        );
        assert_eq!(
            store
                .record(&run.run_id, &proposed.writes[0].key)
                .await
                .unwrap()
                .payload,
            Value::Integer(42)
        );
        proposed.writes[0].payload = Value::Integer(99);
        assert_eq!(
            store.commit(&lease, proposed).await,
            Err(StoreError::IdempotencyConflict)
        );
        assert_eq!(
            store.commit(&lease, transition("late", vec![], 3)).await,
            Err(StoreError::Terminal)
        );
    });
}

#[test]
fn committing_timestamp_rejects_success_after_a_worker_deadline_check() {
    actix::System::new().block_on(async {
        let store = SqliteStore::in_memory(StoreConfig::default())
            .await
            .unwrap();
        let seed = seed("deadline");
        store.create_run(seed.clone()).await.unwrap();
        let lease = store
            .acquire(&seed.run_id, "owner".into(), 0, 100)
            .await
            .unwrap();
        let mut write = write("scope", None, true, 0);
        write.key.family = RecordFamily::Scope;
        write.payload = Value::Map(
            cbor::Map::try_from_entries([
                ("status".into(), Value::Text("succeeded".into())),
                ("deadline_ms".into(), Value::Integer(2)),
            ])
            .unwrap(),
        );
        assert_eq!(
            store
                .commit(&lease, transition("late", vec![write.clone()], 2))
                .await,
            Err(StoreError::Deadline(FailureCode::Timeout))
        );
        assert_eq!(
            store.record(&seed.run_id, &write.key).await,
            Err(StoreError::Missing)
        );
        assert_eq!(store.run_header(&seed.run_id).await.unwrap().sequence, 2);
    });
}

#[test]
fn stale_or_final_record_rolls_back_other_writes_and_creates_no_receipt() {
    actix::System::new().block_on(async {
        let store = SqliteStore::in_memory(StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        store.create_run(run.clone()).await.unwrap();
        let lease = store
            .acquire(&run.run_id, "owner".into(), 0, 100)
            .await
            .unwrap();
        store
            .commit(
                &lease,
                transition("initial", vec![write("z", None, false, 1)], 1),
            )
            .await
            .unwrap();
        let a = write("a", None, false, 2);
        assert_eq!(
            store
                .commit(
                    &lease,
                    transition("stale", vec![a.clone(), write("z", Some(99), false, 3)], 2)
                )
                .await,
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.record(&run.run_id, &a.key).await,
            Err(StoreError::Missing)
        );
        assert_eq!(counts(&store).await, (1, 3, 3));
        store
            .commit(
                &lease,
                transition("finish", vec![write("z", Some(1), true, 4)], 3),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .commit(
                    &lease,
                    transition("revive", vec![a.clone(), write("z", Some(2), false, 5)], 4)
                )
                .await,
            Err(StoreError::Terminal)
        );
        assert_eq!(
            store.record(&run.run_id, &a.key).await,
            Err(StoreError::Missing)
        );
    });
}

#[test]
fn late_old_owner_is_fenced_but_new_owner_can_retrieve_same_command_receipt() {
    actix::System::new().block_on(async {
        let store = SqliteStore::in_memory(StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        store.create_run(run.clone()).await.unwrap();
        let old = store
            .acquire(&run.run_id, "old".into(), 0, 10)
            .await
            .unwrap();
        let original = transition("decision", vec![write("node", None, false, 1)], 1);
        let receipt = store.commit(&old, original.clone()).await.unwrap();
        let new = store
            .acquire(&run.run_id, "new".into(), 10, 20)
            .await
            .unwrap();
        let mut retry = original;
        retry.context.timestamp_ms = 11;
        assert_eq!(
            store.commit(&old, retry.clone()).await,
            Err(StoreError::Fenced)
        );
        assert_eq!(store.commit(&new, retry).await.unwrap(), receipt);
        assert_eq!(counts(&store).await, (1, 4, 4));
    });
}

#[test]
fn publication_failure_rolls_back_records_root_status_journal_and_receipt() {
    actix::System::new().block_on(async {
            let store=SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            let run=seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease=store.acquire(&run.run_id,"owner".into(),0,100).await.unwrap();
            let original=store.run_header(&run.run_id).await.unwrap();
            store.connection.call(|db|db.execute_batch("CREATE TRIGGER fail_outbox BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT,'injected'); END;")).await.unwrap();
            let record=write("node",None,true,1);
            let mut proposal=transition("accept",vec![record.clone()],1);
            proposal.next_status=Some(RunStatus::Succeeded);
            proposal.root=Some(RootReplacement{fingerprint:Digest::from_bytes([3;32]),root_scope:ScopeInstanceId::extended_root(&run.run_id,1,&Limits::default()).unwrap()});
            assert_eq!(store.commit(&lease,proposal.clone()).await,Err(StoreError::Database));
            assert_eq!(store.run_header(&run.run_id).await.unwrap(),original);
            assert_eq!(store.record(&run.run_id,&record.key).await,Err(StoreError::Missing));
            assert_eq!(counts(&store).await,(1,2,2));
            store.connection.call(|db|db.execute_batch("DROP TRIGGER fail_outbox;")).await.unwrap();
            assert_eq!(store.commit(&lease,proposal).await.unwrap().sequence,3);
        });
}

#[test]
fn bounded_journal_pages_replay_rows_and_receipts_without_storage_or_dispatch() {
    actix::System::new().block_on(async {
        let temporary = TempDb::new();
        let store = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        store.create_run(run.clone()).await.unwrap();
        let lease = store
            .acquire(&run.run_id, "owner".into(), 0, 100)
            .await
            .unwrap();
        store
            .commit(
                &lease,
                transition("admit", vec![write("node", None, false, 1)], 1),
            )
            .await
            .unwrap();
        store.renew(&lease, 2, 200).await.unwrap();
        let mut finish = transition("accept", vec![write("node", Some(1), true, 42)], 3);
        finish.next_status = Some(RunStatus::Succeeded);
        let receipt = store.commit(&lease, finish).await.unwrap();
        let replay = replay_pages(&store, &run).await;
        assert_replay(&store, &run, &replay, receipt).await;
        let notices = store.pending_outbox(100).await.unwrap();
        assert_eq!(notices.len(), 5);
        assert_eq!(store.pending_outbox(100).await.unwrap(), notices);
        for notice in &notices {
            store.acknowledge(notice).await.unwrap();
            store.acknowledge(notice).await.unwrap();
        }
        assert!(store.pending_outbox(100).await.unwrap().is_empty());
        store.close().await.unwrap();
        let reopened = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        assert_eq!(
            reopened.run_header(&run.run_id).await.unwrap(),
            *replay.header()
        );
        assert!(reopened.pending_outbox(100).await.unwrap().is_empty());
        reopened.close().await.unwrap();
    });
}

async fn replay_pages(store: &SqliteStore, run: &RunSeed) -> ReplayState {
    let first = store.journal(&run.run_id, 0, 2).await.unwrap();
    let mut replay = ReplayState::begin(&first[0], &Limits::default()).unwrap();
    replay.apply(&first[1], &Limits::default()).unwrap();
    let mut after = 2;
    loop {
        let page = store.journal(&run.run_id, after, 2).await.unwrap();
        if page.is_empty() {
            break;
        }
        for event in &page {
            replay.apply(event, &Limits::default()).unwrap();
            after = event.sequence;
        }
    }
    replay
}

async fn assert_replay(
    store: &SqliteStore,
    run: &RunSeed,
    replay: &ReplayState,
    receipt: CommitReceipt,
) {
    assert_eq!(
        replay.header(),
        &store.run_header(&run.run_id).await.unwrap()
    );
    let key = write("node", None, false, 0).key;
    assert_eq!(
        replay.record(&key).unwrap(),
        &store.record(&run.run_id, &key).await.unwrap()
    );
    assert_eq!(replay.command("accept").unwrap().1, receipt);
    let recorded = store
        .connection
        .call(|db| {
            db.query_row(
                "SELECT request_digest FROM commands WHERE command_id='accept'",
                [],
                |r| r.get::<_, String>(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(replay.command("accept").unwrap().0.to_string(), recorded);
}

#[test]
fn replay_rejects_sequence_gaps_changed_fences_and_final_record_rewrites() {
    actix::System::new().block_on(async {
        let store = SqliteStore::in_memory(StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        store.create_run(run.clone()).await.unwrap();
        let lease = store
            .acquire(&run.run_id, "owner".into(), 0, 100)
            .await
            .unwrap();
        store
            .commit(
                &lease,
                transition("accept", vec![write("node", None, true, 42)], 1),
            )
            .await
            .unwrap();
        let events = store.journal(&run.run_id, 0, 10).await.unwrap();
        let mut replay = ReplayState::begin(&events[0], &Limits::default()).unwrap();
        assert_eq!(
            replay.apply(&events[2], &Limits::default()),
            Err(StoreError::Corrupt)
        );
        let mut changed = events[1].clone();
        let Value::Array(ref mut values) = changed.payload else {
            panic!()
        };
        values[1] = Value::Integer(99);
        assert_eq!(
            replay.apply(&changed, &Limits::default()),
            Err(StoreError::Corrupt)
        );
        replay.apply(&events[1], &Limits::default()).unwrap();
        replay.apply(&events[2], &Limits::default()).unwrap();
        let mut rewrite = events[2].clone();
        rewrite.sequence = 4;
        rewrite.command_id = Some("rewrite".into());
        let Value::Array(ref mut wrapper) = rewrite.payload else {
            panic!()
        };
        let Value::Array(ref mut body) = wrapper[2] else {
            panic!()
        };
        let Value::Array(ref mut writes) = body[0] else {
            panic!()
        };
        let Value::Array(ref mut record) = writes[0] else {
            panic!()
        };
        record[2] = Value::Integer(1);
        assert_eq!(
            replay.apply(&rewrite, &Limits::default()),
            Err(StoreError::Corrupt)
        );
    });
}

#[test]
fn concurrent_expected_revision_acceptance_has_exactly_one_commit() {
    actix::System::new().block_on(async {
        let temporary = TempDb::new();
        let first = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        let second = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        first.create_run(run.clone()).await.unwrap();
        let lease = first
            .acquire(&run.run_id, "owner".into(), 0, 100)
            .await
            .unwrap();
        first
            .commit(
                &lease,
                transition("initial", vec![write("node", None, false, 0)], 1),
            )
            .await
            .unwrap();
        let lease_a = lease.clone();
        let lease_b = lease.clone();
        let a = first.clone();
        let b = second.clone();
        let a = actix::spawn(async move {
            a.commit(
                &lease_a,
                transition("worker-a", vec![write("node", Some(1), false, 1)], 2),
            )
            .await
        });
        let b = actix::spawn(async move {
            b.commit(
                &lease_b,
                transition("worker-b", vec![write("node", Some(1), false, 2)], 2),
            )
            .await
        });
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(a.err().or(b.err()), Some(StoreError::Conflict));
        let record = first
            .record(&run.run_id, &write("node", None, false, 0).key)
            .await
            .unwrap();
        assert_eq!(record.revision, 2);
        assert_eq!(counts(&first).await, (1, 4, 4));
        first.close().await.unwrap();
        second.close().await.unwrap();
    });
}

#[test]
fn aggregate_pages_limits_and_corrupt_record_reads_are_enforced() {
    actix::System::new().block_on(async {
            let mut config = StoreConfig::default();
            config.limits.max_document_bytes = 512;
            let store = SqliteStore::in_memory(config).await.unwrap();
            let run = seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease = store
                .acquire(&run.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            for index in 0..10 {
                store
                    .commit(
                        &lease,
                        transition(
                            &format!("decision-{index}"),
                            vec![write(
                                "node",
                                if index == 0 { None } else { Some(index) },
                                false,
                                index,
                            )],
                            index + 1,
                        ),
                    )
                    .await
                    .unwrap();
            }
assert_page_limits(&store,&run).await;
            let prior = store.run_header(&run.run_id).await.unwrap();
            let mut oversized = transition("too-large", vec![write("large", None, false, 0)], 20);
            oversized.writes[0].payload = Value::Bytes(vec![0; 512]);
            assert_eq!(
                store.commit(&lease, oversized).await,
                Err(StoreError::Invalid)
            );
            assert_eq!(store.run_header(&run.run_id).await.unwrap(), prior);
            store
                .connection
                .call(|db| {
                    db.execute(
                        "UPDATE checkpoint_payloads SET payload=x'ff' WHERE payload_digest IN (SELECT payload_digest FROM record_heads WHERE record_id='node')",
                        [],
                    )
                })
                .await
                .unwrap();
            assert_eq!(
                store
                    .record(&run.run_id, &write("node", None, false, 0).key)
                    .await,
                Err(StoreError::Corrupt)
            );
        });
}

async fn assert_page_limits(store: &SqliteStore, run: &RunSeed) {
    assert_eq!(
        store.journal(&run.run_id, 0, 0).await,
        Err(StoreError::Invalid)
    );
    assert_eq!(
        store.journal(&run.run_id, -1, 1).await,
        Err(StoreError::Invalid)
    );
    assert_eq!(store.pending_outbox(4097).await, Err(StoreError::Invalid));
    let mut total = 0;
    let mut after = 0;
    loop {
        let page = store.journal(&run.run_id, after, 256).await.unwrap();
        if page.is_empty() {
            break;
        }
        assert!(page.len() < 12);
        total += page.len();
        after = page.last().unwrap().sequence;
    }
    assert_eq!(total, 12);
}

#[test]
fn deferred_constraint_failure_at_commit_rolls_back_the_entire_decision() {
    actix::System::new().block_on(async {
            let store=SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            let run=seed("run");store.create_run(run.clone()).await.unwrap();
            let lease=store.acquire(&run.run_id,"owner".into(),0,100).await.unwrap();
            store.connection.call(|db|db.execute_batch("CREATE TABLE injected_failure(run_id TEXT REFERENCES runs(run_id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER fail_commit AFTER INSERT ON outbox BEGIN INSERT INTO injected_failure VALUES('missing-run'); END;")).await.unwrap();
            let record=write("node",None,true,42);
            let proposal=transition("accept",vec![record.clone()],1);
            assert_eq!(store.commit(&lease,proposal.clone()).await,Err(StoreError::Database));
            assert_eq!(counts(&store).await,(1,2,2));
            assert_eq!(store.record(&run.run_id,&record.key).await,Err(StoreError::Missing));
            store.connection.call(|db|db.execute_batch("DROP TRIGGER fail_commit; DROP TABLE injected_failure;")).await.unwrap();
            assert_eq!(store.commit(&lease,proposal).await.unwrap().sequence,3);
        });
}

#[test]
fn creation_is_atomic_with_journal_and_outbox_even_when_notification_insert_fails() {
    actix::System::new().block_on(async {
            let store = SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            store.connection.call(|db| db.execute_batch("CREATE TRIGGER fail_outbox BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT,'injected'); END;")).await.unwrap();
            assert_eq!(store.create_run(seed("run")).await, Err(StoreError::Database));
            assert_eq!(counts(&store).await,(0,0,0));
            store.connection.call(|db| db.execute_batch("DROP TRIGGER fail_outbox;")).await.unwrap();
            store.create_run(seed("run")).await.unwrap();
            assert_eq!(counts(&store).await,(1,1,1));
            assert_eq!(store.create_run(seed("run")).await, Err(StoreError::Conflict));
            assert_eq!(counts(&store).await,(1,1,1));
        });
}

#[test]
fn durable_reopen_and_separate_connections_preserve_fenced_ownership() {
    actix::System::new().block_on(async {
        let temporary = TempDb::new();
        let first = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        first.create_run(run.clone()).await.unwrap();
        let old = first
            .acquire(&run.run_id, "coordinator-a".into(), 10, 20)
            .await
            .unwrap();
        first.renew(&old, 11, 30).await.unwrap();
        let second = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        assert_eq!(
            second
                .acquire(&run.run_id, "coordinator-b".into(), 29, 40)
                .await,
            Err(StoreError::Fenced)
        );
        let current = second
            .acquire(&run.run_id, "coordinator-b".into(), 30, 40)
            .await
            .unwrap();
        assert_eq!(current.fence(), old.fence() + 1);
        assert_eq!(first.renew(&old, 31, 50).await, Err(StoreError::Fenced));
        // A backwards wall-clock observation cannot move committed time back.
        second.renew(&current, 25, 50).await.unwrap();
        let expected = second.run_header(&run.run_id).await.unwrap();
        assert_eq!(expected.last_time_ms, 30);
        assert_eq!(expected.expires_at_ms, Some(50));
        first.close().await.unwrap();
        second.close().await.unwrap();
        let reopened = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        assert_eq!(reopened.run_header(&run.run_id).await.unwrap(), expected);
        let settings = reopened
            .connection
            .call(|db| -> Result<_, StoreError> {
                Ok((
                    db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))?,
                    db.pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))?,
                    db.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(settings, ("wal".into(), 2, true));
        reopened.close().await.unwrap();
    });
}

#[test]
fn concurrent_acquisitions_have_one_winner_and_expired_owners_cannot_renew() {
    actix::System::new().block_on(async {
        let temporary = TempDb::new();
        let a = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        let b = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        let run = seed("run");
        a.create_run(run.clone()).await.unwrap();
        let run_a = run.run_id.clone();
        let run_b = run.run_id.clone();
        let a = a.clone();
        let b = b.clone();
        let left = actix::spawn(async move { a.acquire(&run_a, "a".into(), 0, 10).await });
        let right = actix::spawn(async move { b.acquire(&run_b, "b".into(), 0, 10).await });
        let left = left.await.unwrap();
        let right = right.await.unwrap();
        assert_ne!(left.is_ok(), right.is_ok());
        let winner = left.or(right).unwrap();
        let store = SqliteStore::open(temporary.path(), StoreConfig::default())
            .await
            .unwrap();
        assert_eq!(store.renew(&winner, 10, 20).await, Err(StoreError::Fenced));
        assert_eq!(counts(&store).await, (1, 2, 2));
        store.close().await.unwrap();
    });
}

#[test]
fn failed_fence_commit_rolls_back_owner_sequence_and_timestamp_together() {
    actix::System::new().block_on(async {
            let store=SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            let run=seed("run");
            store.create_run(run.clone()).await.unwrap();
            let original=store.run_header(&run.run_id).await.unwrap();
            store.connection.call(|db| db.execute_batch("CREATE TRIGGER fail_journal BEFORE INSERT ON journal BEGIN SELECT RAISE(ABORT,'injected'); END;")).await.unwrap();
            assert_eq!(store.acquire(&run.run_id,"owner".into(),10,20).await,Err(StoreError::Database));
            assert_eq!(store.run_header(&run.run_id).await.unwrap(),original);
            assert_eq!(counts(&store).await,(1,1,1));
        });
}

#[test]
fn foreign_and_future_databases_are_rejected_without_relabeling() {
    actix::System::new().block_on(async {
        let temporary = TempDb::new();
        let raw = Connection::open(temporary.path(), 1).await.unwrap();
        raw.call(|db| {
            db.execute_batch(
                "CREATE TABLE unrelated(value TEXT); INSERT INTO unrelated VALUES('keep');",
            )
        })
        .await
        .unwrap();
        assert!(matches!(
            SqliteStore::open(temporary.path(), StoreConfig::default()).await,
            Err(StoreError::Schema)
        ));
        let identity = raw
            .call(|db| db.pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0)))
            .await
            .unwrap();
        assert_eq!(identity, 0);
        raw.close().await.unwrap();
        let future = TempDb::new();
        let store = SqliteStore::open(future.path(), StoreConfig::default())
            .await
            .unwrap();
        store
            .connection
            .call(|db| db.pragma_update(None, "user_version", SCHEMA_VERSION + 1))
            .await
            .unwrap();
        store.close().await.unwrap();
        assert!(matches!(
            SqliteStore::open(future.path(), StoreConfig::default()).await,
            Err(StoreError::Schema)
        ));
    });
}

#[test]
fn incompatible_development_versions_are_rejected_without_migrating_run_authority() {
    actix::System::new().block_on(async {
        for version in 1..SCHEMA_VERSION {
            let temporary = TempDb::new();
            let raw = Connection::open(temporary.path(), 1).await.unwrap();
            let run = seed("legacy");
            let legacy = run.clone();
            raw.call(move |db| legacy_database(db, version, legacy))
                .await
                .unwrap();
            assert!(matches!(
                SqliteStore::open(temporary.path(), StoreConfig::default()).await,
                Err(StoreError::Schema)
            ));
            let retained = raw.call(|db| legacy_state(db)).await.unwrap();
            assert_eq!(
                retained,
                (
                    version,
                    (run.root_scope.to_string(), "running".into(), 1, 0),
                    0,
                    1
                )
            );
            raw.close().await.unwrap();
        }
    });
}

fn legacy_database(
    db: &mut rusqlite::Connection,
    version: i64,
    legacy: RunSeed,
) -> Result<(), StoreError> {
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(SCHEMA)?;
    db.pragma_update(None, "application_id", APPLICATION_ID)?;
    db.pragma_update(None, "user_version", version)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    legacy_rows(&tx, legacy)?;
    tx.commit()?;
    Ok(())
}

fn legacy_rows(tx: &rusqlite::Transaction<'_>, legacy: RunSeed) -> Result<(), StoreError> {
    tx.execute("INSERT INTO runs(run_id,fingerprint,root_scope,status,sequence,fence,last_time_ms) VALUES(?1,?2,?3,'running',1,0,0)",params![legacy.run_id.as_str(),legacy.fingerprint.to_string(),legacy.root_scope.to_string()])?;
    let payload = cbor::encode(
        &Value::Array(vec![
            Value::Text(legacy.fingerprint.to_string()),
            Value::Text(legacy.root_scope.to_string()),
        ]),
        &Limits::default(),
    )?;
    // Construct the old minimal layout directly: current append_event
    // also maintains projections that this legacy store must not have.
    tx.execute("INSERT INTO journal(run_id,sequence,event_type,record_version,actor,timestamp_ms,causation,payload) VALUES(?1,1,'run_created','0.1','principal',0,'start-request',?2)",params![legacy.run_id.as_str(),payload])?;
    tx.execute(
        "INSERT INTO outbox(run_id,sequence) VALUES(?1,1)",
        [legacy.run_id.as_str()],
    )?;
    Ok(())
}

type LegacyState = (i64, (String, String, i64, i64), i64, i64);

fn legacy_state(db: &rusqlite::Connection) -> Result<LegacyState, StoreError> {
    let version = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    let header = db.query_row(
        "SELECT root_scope,status,sequence,fence FROM runs WHERE run_id='legacy'",
        [],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        },
    )?;
    let migrated = db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name='graphs' OR name LIKE 'inspection_%'",
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let events = db.query_row("SELECT count(*) FROM journal", [], |r| r.get::<_, i64>(0))?;
    Ok((version, header, migrated, events))
}
