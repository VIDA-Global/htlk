use super::*;
use crate::{
    execution::{ExecutionConfig, ExecutionEngine, step},
    failure::RuntimeFailure,
    records::RunStatus,
    store::StoreError,
};
use std::sync::Mutex;

struct Meter {
    grant: Result<Option<Duration>, FailureCode>,
    settled: Mutex<Vec<Duration>>,
    fail_settle: bool,
    lease: RunLease,
}

impl ProcessingBudget for Meter {
    fn reserve<'a>(&'a self, lease: &'a RunLease) -> McpFuture<'a, Option<ProcessingGrant>> {
        Box::pin(async move {
            assert_eq!(lease.run_id(), self.lease.run_id());
            assert_eq!(lease.owner(), self.lease.owner());
            assert_eq!(lease.fence(), self.lease.fence());
            Ok(self
                .grant
                .map_err(RuntimeFailure::new)?
                .map(|allowance| ProcessingGrant { id: 71, allowance }))
        })
    }

    fn settle<'a>(
        &'a self,
        lease: &'a RunLease,
        grant: ProcessingGrant,
        elapsed: Duration,
    ) -> McpFuture<'a, ()> {
        Box::pin(async move {
            assert_eq!(lease.fence(), self.lease.fence());
            assert_eq!(grant.id, 71);
            assert_eq!(Some(grant.allowance), self.grant.unwrap());
            self.settled.lock().unwrap().push(elapsed);
            if self.fail_settle {
                return Err(RuntimeFailure::new(FailureCode::Policy));
            }
            Ok(())
        })
    }
}

async fn setup(
    grant: Result<Option<Duration>, FailureCode>,
    fail_settle: bool,
) -> (Arc<Runtime>, Arc<Meter>) {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let meter = Arc::new(Meter {
        grant,
        settled: Mutex::default(),
        fail_settle,
        lease,
    });
    let runtime = Arc::into_inner(runtime)
        .unwrap()
        .with_processing_budget(meter.clone());
    (Arc::new(runtime), meter)
}

async fn slice(runtime: &Arc<Runtime>, meter: &Meter) -> Result<Progress, RuntimeError> {
    drive(
        runtime.clone(),
        meter.lease.clone(),
        true,
        1,
        Arc::new(McpCancellation::new()),
    )
    .await
}

#[actix::test]
async fn settled_worker_does_not_advertise_a_metered_wait_before_parking() {
    let (runtime, meter) = setup(Ok(Some(Duration::from_secs(10))), false).await;
    // The fixture reached the wait without a meter. Repeat the observation
    // with metering and hold the worker result back from the coordinator.
    runtime.quiescent.lock().unwrap().clear();
    let lease = &meter.lease;
    let Progress::Quiescent { sequence, wake_at } = drive(
        runtime.clone(),
        lease.clone(),
        false,
        1,
        Arc::new(McpCancellation::new()),
    )
    .await
    .unwrap() else {
        panic!("expected an external wait");
    };
    assert_eq!(meter.settled.lock().unwrap().len(), 1);
    let caller = crate::HostContext::new("alice".into(), &runtime.config.limits).unwrap();
    let inspect = || runtime.inspect_run(&caller, lease.run_id());
    assert!(!inspect().await.unwrap().blocked);
    runtime
        .store
        .park_run(lease, 1000, sequence, wake_at, false)
        .await
        .unwrap()
        .unwrap();
    let parked = inspect().await.unwrap();
    assert!(parked.blocked);
    assert!(parked.header.owner.is_none());
}

#[actix::test]
async fn only_positive_exhaustion_can_terminate_a_waiting_run() {
    let (runtime, meter) = setup(Err(FailureCode::Budget), false).await;
    let before = runtime.store.inspection_position().await.unwrap();
    assert_eq!(
        slice(&runtime, &meter).await.unwrap_err().code(),
        FailureCode::Budget
    );
    assert_eq!(before, runtime.store.inspection_position().await.unwrap());
    assert!(meter.settled.lock().unwrap().is_empty());
    let (runtime, meter) = setup(Ok(None), false).await;
    assert!(matches!(
        slice(&runtime, &meter).await,
        Ok(Progress::Terminal)
    ));
    let caller = crate::HostContext::new("alice".into(), &runtime.config.limits).unwrap();
    let receipt = runtime
        .cancel_run(&caller, meter.lease.run_id(), "late", "after-budget")
        .await
        .unwrap();
    assert_eq!(receipt.status, RunStatus::Failed);
    assert_eq!(
        runtime
            .store
            .run_header(meter.lease.run_id())
            .await
            .unwrap()
            .status,
        RunStatus::Failed
    );
    assert!(meter.settled.lock().unwrap().is_empty());
}

#[actix::test]
async fn parked_recovery_requires_capacity_but_cancelled_validation_reserves_nothing() {
    let (runtime, meter) = setup(Ok(None), false).await;
    let stopped = McpCancellation::new();
    stopped.cancel();
    let before = runtime.store.inspection_position().await.unwrap();
    assert!(matches!(
        validate_wake(&runtime, &meter.lease, &stopped).await,
        Err(RuntimeError::Storage(StoreError::Fenced))
    ));
    assert_eq!(runtime.store.inspection_position().await.unwrap(), before);
    assert_eq!(
        validate_wake(&runtime, &meter.lease, &McpCancellation::new())
            .await
            .unwrap_err()
            .code(),
        FailureCode::Budget
    );
    assert_eq!(
        runtime
            .store
            .run_header(meter.lease.run_id())
            .await
            .unwrap()
            .status,
        RunStatus::Failed
    );
}

#[actix::test]
async fn malformed_reservations_are_settled_without_execution() {
    for invalid in [Duration::ZERO, Duration::from_micros(999), Duration::MAX] {
        let (runtime, meter) = setup(Ok(Some(invalid)), false).await;
        let before = runtime.store.inspection_position().await.unwrap();
        assert_eq!(
            slice(&runtime, &meter).await.unwrap_err().code(),
            FailureCode::Profile
        );
        assert_eq!(before, runtime.store.inspection_position().await.unwrap());
        assert_eq!(*meter.settled.lock().unwrap(), [Duration::ZERO]);
    }
}

#[actix::test]
async fn recovery_settles_once_even_when_ownership_has_changed() {
    let (runtime, meter) = setup(Ok(Some(Duration::from_secs(10))), false).await;
    let run = meter.lease.run_id();
    let end = runtime
        .store
        .run_header(run)
        .await
        .unwrap()
        .expires_at_ms
        .unwrap();
    let next = runtime
        .store
        .acquire(run, "next".into(), end, end + 1000)
        .await
        .unwrap();
    assert!(next.fence() > meter.lease.fence());
    let before = runtime.store.inspection_position().await.unwrap();
    assert!(matches!(
        recovery::validate_cancel(&runtime, &meter.lease, &McpCancellation::new()).await,
        Err(RuntimeError::Storage(StoreError::Fenced))
    ));
    assert_eq!(before, runtime.store.inspection_position().await.unwrap());
    assert!(matches!(
        slice(&runtime, &meter).await,
        Err(RuntimeError::Storage(StoreError::Fenced))
    ));
    assert_eq!(meter.settled.lock().unwrap().len(), 1);
}

#[actix::test]
async fn uncertain_settlement_stops_without_automatic_retry_or_durable_failure() {
    let (runtime, meter) = setup(Ok(Some(Duration::from_secs(10))), true).await;
    let config = ExecutionConfig {
        pure_batch_steps: crate::execution::MAX_PURE_STEPS + 1,
        ..Default::default()
    };
    assert!(ExecutionEngine::launch(runtime.clone(), config.clone()).is_err());
    assert!(
        ExecutionEngine::launch_with_options(runtime.clone(), config, Default::default()).is_err()
    );
    assert_eq!(
        slice(&runtime, &meter).await.unwrap_err().code(),
        FailureCode::Policy
    );
    assert_eq!(meter.settled.lock().unwrap().len(), 1);
    assert!(
        !runtime
            .store
            .run_header(meter.lease.run_id())
            .await
            .unwrap()
            .status
            .is_terminal()
    );
}

#[actix::test]
async fn expired_window_blocks_graph_commits_but_does_not_leak_outside_the_slice() {
    let (runtime, meter) = setup(Ok(Some(Duration::from_secs(10))), false).await;
    let before = runtime.store.inspection_position().await.unwrap();
    DEADLINE
        .scope(Instant::now(), async {
            assert_eq!(timeout(1).unwrap_err().code(), FailureCode::Budget);
            let error = step::commit(
                &runtime,
                &meter.lease,
                "expired".into(),
                vec![],
                Some(RunStatus::Succeeded),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code(), FailureCode::Budget);
        })
        .await;
    assert_eq!(before, runtime.store.inspection_position().await.unwrap());
    assert_eq!(timeout(55).unwrap(), 55);
    DEADLINE
        .scope(Instant::now() + Duration::from_secs(5), async {
            assert_eq!(timeout(20).unwrap(), 20);
            assert!(timeout(6000).unwrap() <= 5000);
        })
        .await;
    assert!(matches!(
        slice(&runtime, &meter).await,
        Ok(Progress::Changed)
    ));
    assert_eq!(meter.settled.lock().unwrap().len(), 1);
}
