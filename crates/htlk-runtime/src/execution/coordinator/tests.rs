use super::*;

async fn coordinator() -> Coordinator {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    for_lease(runtime, lease)
}

pub(in crate::execution) fn for_lease(runtime: Arc<Runtime>, lease: RunLease) -> Coordinator {
    let config = ExecutionConfig {
        poll_interval: Duration::from_secs(2),
        ..Default::default()
    };
    // Drive handlers directly without a competing discovery loop.
    let supervisor = Context::<Supervisor>::new();
    Coordinator {
        _lifetime: tokio::sync::watch::channel(()).0,
        stop: Arc::new(crate::mcp::McpCancellation::new()),
        options: Default::default(),
        runtime,
        config,
        run: lease.run_id().clone(),
        owner: "owner".into(),
        state: CoordinationState::Recovering(lease),
        busy: false,
        renewing: false,
        workers: SyncArbiter::start(1, || Worker {
            _lifetime: tokio::sync::watch::channel(()).0,
        }),
        parent: supervisor.address().downgrade(),
        initial_time: 1000,
        renew_after: 1001,
        checking: false,
        deadlines: None,
        deadline_wake: None,
        deadline_hint: None,
        verified_inputs: Default::default(),
        working: None,
    }
}

#[test]
fn deadline_delays_are_relative_and_elapsed_deadlines_are_immediate() {
    assert_eq!(deadline_delay(1075, 1000), Duration::from_millis(75));
    assert_eq!(deadline_delay(1000, 1000), Duration::ZERO);
    assert_eq!(deadline_delay(0, i64::MAX), Duration::ZERO);
}

#[actix::test]
async fn pending_deadline_checks_retain_the_earliest_worker_hint_and_never_defer_a_wake() {
    let mut actor = coordinator().await;
    let mut ctx = Context::new();
    actor.handle(CheckDeadline, &mut ctx);
    assert!(actor.checking);
    let mut working = Some(working::WorkingSet::default());
    for at in [1800, 1300, 1700] {
        working.as_mut().unwrap().deadline_hint = Some(at);
        actor.restore(&mut ctx, &mut working);
        assert!(working.as_ref().unwrap().deadline_hint.is_none());
        assert!(actor.deadline_wake.is_none());
    }
    assert_eq!(actor.deadline_hint.take(), Some(1300));
    actor.checking = false;
    let before = Instant::now();
    actor.wake_deadline(&mut ctx, Duration::from_secs(60));
    let (scheduled, first) = actor.deadline_wake.unwrap();
    assert!(scheduled >= before + actor.config.poll_interval);
    assert!(scheduled <= Instant::now() + actor.config.poll_interval);
    actor.wake_deadline(&mut ctx, Duration::from_secs(5));
    assert_eq!(actor.deadline_wake, Some((scheduled, first)));
    actor.wake_deadline(&mut ctx, Duration::ZERO);
    assert_ne!(actor.deadline_wake.unwrap().1, first);
}

#[actix::test]
async fn renewal_starts_at_the_boundary_and_recoverable_work_does_not_stop_the_actor() {
    let mut actor = coordinator().await;
    let mut ctx = Context::new();
    actor.handle(RenewLease, &mut ctx);
    assert!(!actor.renewing);
    actor.renew_after = 1000;
    actor.handle(RenewLease, &mut ctx);
    assert!(actor.renewing);
    for result in [
        Ok(step::Progress::Blocked),
        Err(StoreError::Conflict.into()),
        Err(StoreError::Terminal.into()),
    ] {
        actor.progress(&mut ctx, Ok(result));
        assert!(ctx.state().alive());
        assert!(!actor.state.is_recovered());
    }
    actor.progress(&mut ctx, Ok(Ok(step::Progress::Changed)));
    assert!(actor.state.is_recovered());
    actor.handle(Stop, &mut ctx);
    assert!(actor.stop.is_cancelled());
    assert!(!ctx.state().alive());
}
