use super::*;

#[actix::test]
async fn tuning_rejects_empty_budgets_and_launch_honors_the_host_ceiling() {
    use crate::RuntimeTuning;

    for invalid in [
        RuntimeTuning {
            inspection_attempts: 0,
            ..Default::default()
        },
        RuntimeTuning {
            extension_attempts: 0,
            ..Default::default()
        },
        RuntimeTuning {
            max_pure_batch_steps: 0,
            ..Default::default()
        },
        RuntimeTuning {
            max_pure_batch_steps: usize::MAX,
            ..Default::default()
        },
    ] {
        let (runtime, _, _, _) = step::tests::waiting_run().await;
        let result = Arc::into_inner(runtime).unwrap().with_tuning(invalid);
        assert_eq!(result.err().unwrap().code(), FailureCode::Profile);
    }

    let (runtime, _, _, _) = step::tests::waiting_run().await;
    let runtime = Arc::new(
        Arc::into_inner(runtime)
            .unwrap()
            .with_tuning(RuntimeTuning {
                max_pure_batch_steps: 3,
                ..Default::default()
            })
            .unwrap(),
    );
    let launch = |pure_batch_steps| {
        ExecutionEngine::launch(
            runtime.clone(),
            ExecutionConfig {
                pure_batch_steps,
                scope: ExecutionScope::Attached,
                ..Default::default()
            },
        )
    };
    for steps in [0, 4] {
        assert_eq!(launch(steps).err().unwrap().code(), FailureCode::Profile);
    }
    launch(3).unwrap().shutdown_and_confirm().await;
}

#[actix::test]
async fn rejected_scheduler_settings_leave_the_runtime_available_for_launch() {
    let (runtime, _, _, _) = step::tests::waiting_run().await;
    let config = ExecutionConfig::default();
    for change in [
        |o: &mut ExecutionOptions| o.worker_ceiling = 1,
        |o: &mut ExecutionOptions| o.run_ceiling = 63,
        |o: &mut ExecutionOptions| o.attachment_ceiling = 4095,
        |o: &mut ExecutionOptions| o.min_lease_ms = 2,
        |o: &mut ExecutionOptions| o.min_lease_ms = 30001,
        |o: &mut ExecutionOptions| o.max_poll_interval = Duration::from_millis(19),
        |o: &mut ExecutionOptions| o.reconciliation_interval = Duration::ZERO,
        |o: &mut ExecutionOptions| o.reconciliation_interval = Duration::MAX,
    ] {
        let mut options = ExecutionOptions::default();
        change(&mut options);
        assert!(
            ExecutionEngine::launch_with_options(runtime.clone(), config.clone(), options).is_err()
        );
    }
    let options = ExecutionOptions {
        worker_ceiling: config.workers,
        min_lease_ms: config.lease_ms,
        max_poll_interval: config.poll_interval,
        ..Default::default()
    };
    ExecutionEngine::launch_with_options(runtime, config, options)
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

async fn supervisor() -> (Supervisor, RunId) {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let actor = Supervisor {
        lifetime: tokio::sync::watch::channel(()).0,
        stop: Arc::new(crate::mcp::McpCancellation::new()),
        options: Default::default(),
        runtime,
        config: ExecutionConfig {
            scope: ExecutionScope::Attached,
            max_runs: 2,
            ..Default::default()
        },
        workers: SyncArbiter::start(1, || Worker {
            _lifetime: tokio::sync::watch::channel(()).0,
        }),
        active: BTreeMap::new(),
        attached: BTreeSet::new(),
        polling: false,
        hinted: false,
        wake: None,
        next_eligible: None,
        cursor: None,
    };
    (actor, lease.run_id().clone())
}

struct HoldWorker(
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);

impl Message for HoldWorker {
    type Result = ();
}

impl Handler<HoldWorker> for Supervisor {
    type Result = ();

    fn handle(&mut self, msg: HoldWorker, _: &mut Self::Context) {
        self.workers.do_send(msg);
    }
}

impl Handler<HoldWorker> for Worker {
    type Result = ();

    fn handle(&mut self, msg: HoldWorker, _: &mut Self::Context) {
        msg.0.send(()).unwrap();
        let _ = msg.1.recv_timeout(Duration::from_secs(10));
    }
}

#[actix::test]
async fn stop_acknowledgement_cannot_confirm_a_live_worker() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let config = ExecutionConfig {
        scope: ExecutionScope::Attached,
        ..Default::default()
    };
    let engine = ExecutionEngine::launch(runtime.clone(), config.clone()).unwrap();
    let other = engine.clone();
    let (entered, active) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    engine.address.do_send(HoldWorker(entered, held));
    active.await.unwrap();
    engine.shutdown().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(10), other.shutdown_and_confirm())
            .await
            .is_err()
    );
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(engine.shutdown_and_confirm(), other.shutdown_and_confirm());
        drop(other);
        let replacement = ExecutionEngine::launch(runtime.clone(), config.clone()).unwrap();
        engine.shutdown_and_confirm().await;
        assert!(engine.attach_run(lease.run_id()).await.is_err());
        assert!(ExecutionEngine::launch(runtime.clone(), config).is_err());
        replacement.shutdown_and_confirm().await;
    })
    .await
    .unwrap();
    assert_eq!(
        before,
        runtime.store.run_header(lease.run_id()).await.unwrap()
    );
}

#[actix::test]
async fn attachment_pages_keep_the_earliest_eligibility_until_the_last_page() {
    let (mut actor, run) = supervisor().await;
    let mut ctx = Context::new();
    actor.schedule(&mut ctx, Duration::ZERO);
    assert!(actor.wake.is_none());
    actor.attached.insert(run.clone());
    let earliest = Instant::now() + Duration::from_secs(1);
    let page = |runs, next| {
        Ok(Discovery {
            runs,
            ready: vec![],
            next: Some(next),
        })
    };
    actor.discovered(&mut ctx, 1, page(vec![run.clone()], earliest));
    assert_eq!(actor.cursor, Some(run));
    assert_eq!(actor.next_eligible, Some(earliest));
    assert!(actor.wake.is_none());
    actor.discovered(&mut ctx, 1, page(vec![], earliest + Duration::from_secs(1)));
    assert!(actor.cursor.is_none());
    assert!(actor.next_eligible.is_none());
    assert!(actor.wake.is_some());
}

#[actix::test]
async fn duplicate_and_over_capacity_discovery_cannot_replace_an_active_coordinator() {
    let (mut actor, run) = supervisor().await;
    let mut ctx = Context::new();
    actor.config.scope = ExecutionScope::All;
    actor.schedule(&mut ctx, Duration::from_secs(1));
    assert!(actor.wake.is_some());
    actor.handle(Poll, &mut ctx);
    assert!(actor.polling && actor.wake.is_none());
    actor.handle(Poll, &mut ctx);
    assert!(actor.hinted);
    let active = Context::<Coordinator>::new();
    let other = RunId::new("other".into(), &actor.runtime.config.limits).unwrap();
    actor.active.insert(run.clone(), active.address());
    actor.start_ready(&mut ctx, vec![(run.clone(), "duplicate".into(), 1000)]);
    assert_eq!(actor.active[&run], active.address());
    actor.active.insert(other, active.address());
    let third = RunId::new("third".into(), &actor.runtime.config.limits).unwrap();
    actor.start_ready(&mut ctx, vec![(third, "overflow".into(), 1000)]);
    assert_eq!(actor.active.len(), 2);
    actor.cursor = Some(run);
    actor.next_eligible = Some(Instant::now());
    actor.schedule(&mut ctx, Duration::ZERO);
    assert!(!actor.hinted);
    assert!(actor.cursor.is_none() && actor.next_eligible.is_none());
    assert!(actor.wake.is_none());
}
