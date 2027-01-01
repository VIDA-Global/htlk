use super::*;

#[cfg(feature = "postgres")]
#[path = "../../../../tests/support/commit_proxy.rs"]
#[allow(dead_code)]
mod commit_proxy;

fn seed(name: &str) -> RunSeed {
    let limits = Limits::default();
    let run_id = RunId::new(name.into(), &limits).unwrap();
    RunSeed {
        root_scope: ScopeInstanceId::root(&run_id, &limits).unwrap(),
        run_id,
        fingerprint: Digest::from_bytes([1; 32]),
        actor: "host".into(),
        causation: "start".into(),
        timestamp_ms: 0,
    }
}

fn write(id: &str, revision: Option<i64>, value: i64) -> RecordWrite {
    RecordWrite {
        key: RecordKey {
            family: RecordFamily::Observation,
            id: id.into(),
        },
        expected_revision: revision,
        final_record: false,
        payload: Value::Integer(value),
    }
}

fn transition(command: &str, writes: Vec<RecordWrite>, time: i64) -> Transition {
    Transition {
        context: TransitionContext {
            command_id: command.into(),
            actor: "host".into(),
            causation: "test".into(),
            timestamp_ms: time,
        },
        writes,
        next_status: None,
        root: None,
        expected_fingerprint: None,
    }
}

mod batch;
#[cfg(feature = "sqlite")]
mod expiry;
mod frozen;
#[cfg(feature = "sqlite")]
mod integrity;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "sqlite")]
mod ranges;
#[cfg(feature = "sqlite")]
mod shared_keys;
use batch::batch_abort_contract;
#[cfg(feature = "sqlite")]
use expiry::initialization_and_expiry;
use frozen::frozen_contract;

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_frozen_snapshots_paging_filters_and_independent_changes() {
    actix::System::new().block_on(async {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        frozen_contract(&store).await;
        let other = Store::in_memory(StoreConfig::default()).await.unwrap();
        let pin = store.inspection_position().await.unwrap();
        assert_eq!(
            other
                .inspection_runs(Some(&pin), InspectionRunFilter::default(), 0, 1)
                .await
                .err(),
            Some(StoreError::Invalid)
        );
    });
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_initialization_is_one_boundary_and_expiry_does_not_hold_content() {
    actix::System::new().block_on(async {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        let (artifact, expired) = initialization_and_expiry(&store).await;
        expiry::sqlite_projection_damage(&store, &artifact, &expired).await;
    });
}

#[cfg(feature = "sqlite")]
#[actix::test]
async fn sqlite_batch_failure_rolls_back_the_whole_boundary() {
    batch_abort_contract(&Store::in_memory(StoreConfig::default()).await.unwrap()).await;
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_projection_failure_and_uncommitted_writes_publish_no_boundary() {
    actix::System::new().block_on(async {
        let path=std::env::temp_dir().join(format!("htlk-inspection-{}-{}.sqlite",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let store=Store::open(&path,StoreConfig::default()).await.unwrap();
        let reader=Store::open(&path,StoreConfig::default()).await.unwrap();
        let run=seed("atomic");
        store.create_run(run.clone()).await.unwrap();
        let lease=store.acquire(&run.run_id,"owner".into(),0,100).await.unwrap();
        let before=reader.open_inspection_snapshot(&run.run_id,None).await.unwrap();
        let prepared=transitions::PreparedTransition::new(&lease,transition("held",vec![write("a",None,1)],1),&Limits::default()).unwrap();
        let (ready_tx,ready_rx)=tokio::sync::oneshot::channel();
        let (release_tx,release_rx)=std::sync::mpsc::channel();
        let writer=store.clone();
        let pending=actix::spawn(async move {
            writer.connection.call(move |db| -> Result<(),StoreError> {
                let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                prepared.apply(&tx,&lease,&Limits::default())?;
                ready_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                // Deliberately roll back after all projection writes.
                Ok(())
            }).await.unwrap();
        });
        ready_rx.await.unwrap();
        assert_eq!(reader.open_inspection_snapshot(&run.run_id,None).await.unwrap(),before);
        assert!(reader.inspection_changes(0,Some(before.position()),100).await.unwrap().iter().all(|c| c.key.is_none()));
        release_tx.send(()).unwrap();
        pending.await.unwrap();
        assert_eq!(reader.inspection_position().await.unwrap(),*before.position());
        store.connection.call(|db| db.execute_batch("CREATE TRIGGER reject_projection BEFORE INSERT ON inspection_changes WHEN new.record_number IS NOT NULL BEGIN SELECT RAISE(ABORT,'injected'); END")).await.unwrap();
        let lease=store.acquire(&run.run_id,"replacement".into(),100,200).await.unwrap();
        let failed_before=reader.inspection_position().await.unwrap();
        assert_eq!(store.commit(&lease,transition("failed",vec![write("a",None,1)],101)).await,Err(StoreError::Database));
        assert_eq!(reader.inspection_position().await.unwrap(),failed_before);
        assert_eq!(reader.record(&run.run_id,&write("a",None,0).key).await,Err(StoreError::Missing));
        store.close().await.unwrap();
        reader.close().await.unwrap();
        let reopened=Store::open(&path,StoreConfig::default()).await.unwrap();
        assert_eq!(reopened.inspection_position().await.unwrap(),failed_before);
        assert_eq!(reopened.open_inspection_snapshot(&run.run_id,Some(before.position())).await.unwrap(),before);
        reopened.close().await.unwrap();
        std::fs::remove_file(&path).unwrap();
    });
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_byte_bounded_pages_make_progress_without_losing_rows() {
    actix::System::new().block_on(async {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        for n in 0..8 {
            store
                .create_run(seed(&format!("{n}{}", "x".repeat(120))))
                .await
                .unwrap();
        }
        let mut bounded = store.clone();
        bounded.config.limits.max_document_bytes = 512;
        let mut after = 0;
        let mut runs = Vec::new();
        loop {
            let page = bounded
                .inspection_runs(None, InspectionRunFilter::default(), after, 100)
                .await
                .unwrap();
            assert!(page.runs.len() <= 2);
            runs.extend(page.runs);
            match page.next {
                Some(next) => {
                    assert!(next > after);
                    after = next
                },
                None => break,
            }
        }
        assert_eq!(runs.len(), 8);
        let mut after = 0;
        let mut changes = Vec::new();
        loop {
            let page = bounded.inspection_changes(after, None, 100).await.unwrap();
            if page.is_empty() {
                break;
            }
            after = advance(after, page.iter().map(|change| change.cursor));
            changes.extend(page);
        }
        assert_eq!(changes.len(), 8);
        let run = &runs[0].run_id;
        let lease = store.acquire(run, "owner".into(), 0, 100).await.unwrap();
        let writes = (0..5)
            .map(|n| RecordWrite {
                payload: Value::Bytes(vec![n as u8; 180]),
                ..write(&format!("record-{n}"), None, 0)
            })
            .collect();
        store
            .commit(&lease, transition("records", writes, 1))
            .await
            .unwrap();
        let snapshot = store.open_inspection_snapshot(run, None).await.unwrap();
        let mut after = 0;
        let mut records = Vec::new();
        loop {
            let page = bounded
                .inspection_record_page(&snapshot, RecordFamily::Observation, after, 100)
                .await
                .unwrap();
            if page.is_empty() {
                break;
            }
            assert!(page.len() < 5);
            after = advance(after, page.iter().map(|record| record.cursor));
            records.extend(page);
        }
        assert_eq!(records.len(), 5);
    });
}

#[cfg(feature = "sqlite")]
fn advance(after: i64, cursors: impl Iterator<Item = i64>) -> i64 {
    cursors.fold(after, |previous, next| {
        assert!(next > previous);
        next
    })
}
