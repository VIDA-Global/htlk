use super::*;
use crate::{HostContext, NativeRegistry, Runtime, store::runs::HostRequest};
use std::sync::Arc;
use tokio::sync::watch;

#[tokio::test]
async fn routing_requires_an_exact_scope_and_never_reassigns_a_retry() {
    let path = std::env::temp_dir().join(format!("htlk-assign-{}.sqlite", std::process::id()));
    let data = DataStore::open_sqlite(&path, Default::default())
        .await
        .unwrap();
    let owner = "a".repeat(32);
    let caller = HostContext::new("alice".into(), &Limits::default()).unwrap();
    let fp = Digest::from_bytes([1; 32]);
    let mut request = HostRequest {
        principal: caller.principal().into(),
        method: "other".into(),
        target: fp.to_string(),
        key: "start".into(),
        digest: fp,
    };
    let lookup = || data.start_owner(&caller, fp, "start");
    assert_eq!(
        data.assign(&request, &owner).await,
        Err(StoreError::Invalid)
    );
    request.method = "start_run".into();
    assert_eq!(data.assign(&request, "").await, Err(StoreError::Invalid));
    assert_eq!(lookup().await.unwrap(), None);
    let before = data.write_metrics();
    data.assign(&request, &owner).await.unwrap();
    let assigned = data.write_metrics();
    assert_eq!(assigned.operations, before.operations + 1);
    assert_eq!(assigned.rows, before.rows + 1);
    data.assign(&request, &owner).await.unwrap();
    assert_eq!(data.write_metrics(), assigned);
    request.digest = Digest::from_bytes([2; 32]);
    assert_eq!(
        data.assign(&request, &"b".repeat(32)).await,
        Err(StoreError::Fenced)
    );
    assert_eq!(lookup().await.unwrap(), Some(owner));
    assert_eq!(
        data.start_owner(&caller, fp, "start\0").await.unwrap(),
        None
    );
    {
        let db = ::rusqlite::Connection::open(&path).unwrap();
        db.execute("UPDATE start_assignments SET scope=x'00'", [])
            .unwrap();
        assert_eq!(lookup().await, Err(StoreError::Corrupt));
    }
    data.close().await.unwrap();
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn reporting_drains_committed_positions_and_rejects_inconsistent_history() {
    let path = std::env::temp_dir().join(format!("htlk-feed-{}.sqlite", std::process::id()));
    let data = DataStore::open_sqlite(path.with_extension("data"), Default::default())
        .await
        .unwrap();
    let local = ExecutionStore::initialize(&path, Default::default(), &data)
        .await
        .unwrap();
    let (graph, bytes) = registration::tests::executable();
    let mut registry = NativeRegistry::new(&Limits::default()).unwrap();
    registry.link_policy(graph.policy()).unwrap();
    let host = Runtime::new(
        local.clone(),
        Arc::new(registry),
        Arc::new(owner::Policy),
        Default::default(),
    )
    .unwrap()
    .with_data_store(data.clone())
    .unwrap();
    let caller = HostContext::new("alice".into(), &Limits::default()).unwrap();
    host.register_graph(&caller, &bytes, &[]).await.unwrap();
    for key in ["first", "second"] {
        host.start_run(&caller, graph.fingerprint(), &Default::default(), key, None)
            .await
            .unwrap();
    }
    let changes = local.inspection_changes(0, None, 256).await.unwrap();
    assert!(changes.len() > 2);
    // Verify the bounded handoff before letting the background task drain
    // the remainder. It must resume after the first header and record.
    assert_eq!(data.publish_changes(&local, 2).await.unwrap(), 2);
    let first = data.summaries(None, 2).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].run_id, changes[0].run_id);
    drain(&data, &local).await;
    let limit = data.config().max_page_size;
    assert_eq!(data.summaries(None, 0).await, Err(StoreError::Invalid));
    assert_eq!(
        data.summaries(None, limit + 1).await,
        Err(StoreError::Invalid)
    );
    let page = data.summaries(None, limit).await.unwrap();
    assert_eq!(page.len(), 2);
    for summary in &page {
        let header = local.run_header(&summary.run_id).await.unwrap();
        assert_eq!(summary.sequence, header.sequence);
        assert_eq!(summary.status, header.status);
        assert_eq!(summary.owner, local.owner());
    }
    assert_eq!(data.publish_changes(&local, limit).await.unwrap(), 0);
    data.replay_reports(&local).await.unwrap();
    assert_eq!(
        data.publish_changes(&local, limit).await.unwrap(),
        changes.len()
    );
    assert_eq!(data.summaries(None, limit).await.unwrap(), page);
    corrupt_history(&data, &local, &path).await;
    assert_eq!(data.summaries(None, 2).await, Err(StoreError::Corrupt));
    local.close().await.unwrap();
    data.close().await.unwrap();
    std::fs::remove_file(path.with_extension("data")).unwrap();
    std::fs::remove_file(path).unwrap();
}

async fn drain(data: &DataStore, local: &ExecutionStore) {
    // Settings must be validated even when the host already requested stop.
    let (stop, signal) = watch::channel(true);
    for idle in [Duration::ZERO, Duration::MAX] {
        assert_eq!(
            data.report_until(local, 1, idle, signal.clone()).await,
            Err(StoreError::Invalid)
        );
    }
    stop.send(false).unwrap();
    let publish = data.report_until(local, 1, Duration::from_secs(60), signal);
    let observe = async {
        while let [_] = data.summaries(None, 2).await.unwrap().as_slice() {
            tokio::task::yield_now().await;
        }
        stop.send(true).unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(publish, observe).0.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(data.summaries(None, 2).await.unwrap().len(), 2);
    // Stop can arrive between a header and its record-only changes.
    let pending = data.publish_changes(local, 256).await.unwrap();
    assert!(pending < local.inspection_changes(0, None, 256).await.unwrap().len());
}

async fn corrupt_history(data: &DataStore, local: &ExecutionStore, path: &Path) {
    data.replay_reports(local).await.unwrap();
    let db = ::rusqlite::Connection::open(path).unwrap();
    db.execute(
        "UPDATE inspection_changes SET sequence=sequence+1 WHERE record_number IS NULL",
        [],
    )
    .unwrap();
    assert_eq!(
        data.publish_changes(local, 256).await,
        Err(StoreError::Corrupt)
    );
    let reports = ::rusqlite::Connection::open(path.with_extension("data")).unwrap();
    reports
        .execute("UPDATE run_summaries SET owner='invalid'", [])
        .unwrap();
}
