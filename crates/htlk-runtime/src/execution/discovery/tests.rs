use super::*;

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
        stop: Arc::new(crate::mcp::McpCancellation::new()),
        options: Default::default(),
        runtime,
        config: ExecutionConfig {
            scope: ExecutionScope::Attached,
            max_runs: 2,
            ..Default::default()
        },
        workers: SyncArbiter::start(1, || Worker),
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
