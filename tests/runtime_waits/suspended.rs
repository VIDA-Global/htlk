use super::*;
use budget::Budget;

#[actix::test]
async fn parked_cancellation_needs_no_execution_grant() {
    let path = std::env::temp_dir().join(format!("htlk-cancel-{}.db", std::process::id()));
    let store = SqliteStore::open(&path, StoreConfig::default())
        .await
        .unwrap();
    let budget = Arc::new(Budget::default());
    let (runtime, engine, clock, run, store) = setup_with(store, Some(budget.clone())).await;
    let alice = context("alice");
    let wait = open(&runtime, &run).await;
    let grants = budget.suspend(&runtime, &alice, &run, false).await;
    let denied = runtime
        .submit_reply(&alice, wait, Value::Text("answer".into()), "reply")
        .await;
    assert_eq!(denied.unwrap_err().code(), FailureCode::Policy);
    assert_eq!(budget.refused.load(Ordering::SeqCst), 1);
    let parked = store.run_header(&run).await.unwrap();
    assert!(parked.owner.is_none());
    assert_eq!(parked.status, RunStatus::Running);
    let denied = runtime
        .cancel_run(&context("bob"), &run, "stop", "cancel")
        .await;
    assert_eq!(denied.unwrap_err().code(), FailureCode::Policy);
    assert_eq!(store.run_header(&run).await.unwrap(), parked);
    clock.0.store(1499, Ordering::SeqCst);
    let cancel = || runtime.cancel_run(&alice, &run, "stop", "cancel");
    let (first, concurrent) = tokio::join!(cancel(), cancel());
    let receipt = first.unwrap();
    assert_eq!(concurrent.unwrap(), receipt);
    assert_eq!(receipt.status, RunStatus::Cancelled);
    let terminal = store.run_header(&run).await.unwrap();
    assert_eq!(terminal.status, RunStatus::Cancelled);
    assert_eq!(terminal.fence, parked.fence + 1);
    assert_eq!(
        runtime
            .reconcile_reply(&alice, wait, Value::Text("answer".into()), "reply")
            .await
            .unwrap(),
        None
    );
    engine.shutdown().await.unwrap();
    drop(runtime);
    store.close().await.unwrap();

    clock.0.store(2000, Ordering::SeqCst);
    let store = SqliteStore::open(&path, StoreConfig::default())
        .await
        .unwrap();
    let (_, registry) = native_compiler();
    let runtime = Runtime::new(
        store.clone(),
        Arc::new(registry),
        Arc::new(Policy),
        RuntimeConfig::default(),
    )
    .unwrap()
    .with_clock(clock)
    .with_processing_budget(budget.clone());
    let before = store.inspection_position().await.unwrap();
    assert_eq!(
        runtime
            .cancel_run(&alice, &run, "stop", "cancel")
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(
        runtime
            .cancel_run(&alice, &run, "changed", "cancel")
            .await
            .unwrap_err()
            .code(),
        FailureCode::IdempotencyConflict
    );
    assert_eq!(store.inspection_position().await.unwrap(), before);
    assert_eq!(budget.refused.load(Ordering::SeqCst), 1);
    budget.assert_idle(grants);
    drop(runtime);
    store.close().await.unwrap();
    support::store::remove_file(path).unwrap();
}
