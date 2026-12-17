use super::*;

#[test]
fn receiver_budgets_require_one_full_row_and_bound_active_slots_by_record_count() {
    let timing = McpReceivedTaskTiming {
        default_ttl_ms: 1,
        maximum_ttl_ms: 1,
        poll_interval_ms: 1,
    };
    let configure = |rows, active, result, total| {
        McpReceivedTaskLimits::new(rows, active, timing, result, total)
    };
    for (rows, active, result, total) in [
        (0, 1, 256, 1280),
        (1, 0, 256, 1280),
        (1, 2, 256, 1280),
        (65_537, 1, 256, 1280),
        (1, 1, 255, 1280),
        (1, 1, 256, 1279),
        (1, 1, 256, isize::MAX as usize + 1),
        (1, 1, usize::MAX, isize::MAX as usize),
    ] {
        assert!(matches!(
            configure(rows, active, result, total),
            Err(StoreError::Invalid)
        ));
    }
    let budget = configure(65_536, 65_536, 256, 1280).unwrap();
    assert_eq!(budget.records(), 65_536);
    assert_eq!(budget.active(), 65_536);
    assert_eq!(budget.result_bytes(), 256);
    configure(2, 1, 256, isize::MAX as usize).unwrap();
}

#[test]
fn receiver_timing_distinguishes_protocol_dates_from_signed_poll_intervals() {
    let configure = |default_ttl_ms, maximum_ttl_ms, poll_interval_ms| {
        let timing = McpReceivedTaskTiming {
            default_ttl_ms,
            maximum_ttl_ms,
            poll_interval_ms,
        };
        McpReceivedTaskLimits::new(1, 1, timing, 256, 1280)
    };
    let last = 253_402_300_799_999;
    let poll = i64::MAX as u64;
    let budget = configure(1, last, poll).unwrap();
    assert_eq!(budget.default_ttl_ms(), 1);
    assert_eq!(budget.maximum_ttl_ms(), last);
    assert_eq!(budget.poll_interval_ms(), poll);
    for (default, max, interval) in [
        (0, 1, 1),
        (2, 1, 1),
        (1, last + 1, 1),
        (1, 1, 0),
        (1, 1, poll + 1),
    ] {
        assert!(matches!(
            configure(default, max, interval),
            Err(StoreError::Invalid)
        ));
    }
}

#[actix::test]
async fn acceptance_preserves_original_task_identity_while_the_live_view_requests_input() {
    use crate::mcp::client::{McpTaskState, McpTaskStatus, mcp_related_task_id};
    let f = Fixture::new().await;
    let id = f.receive(1, "elicitation/create").await;
    let task = f.create(id).await.unwrap();
    let limits = &Limits::default();
    let original = task.acceptance(limits).unwrap();
    assert_eq!(
        mcp_related_task_id(original.value()).unwrap(),
        Some(task.task_id())
    );
    let pending = f
        .store
        .set_mcp_received_task_input(&f.owner, f.source, task.task_id(), true, 20)
        .await
        .unwrap();
    assert_eq!(pending.interaction_id(), id);
    assert_eq!(pending.server(), f.source.server);
    assert_eq!(pending.session(), f.source.session);
    assert_eq!(pending.method(), "elicitation/create");
    assert_eq!(pending.expires_ms(), 110);
    assert_eq!(pending.ttl_ms(), 100);
    assert!(pending.result().is_none());
    assert_eq!(pending.acceptance(limits).unwrap(), original);
    let live = McpTaskState::from_document(pending.protocol_task(limits).unwrap(), limits).unwrap();
    assert_eq!(live.status(), McpTaskStatus::InputRequired);
    assert_eq!(live.task_id(), task.task_id());
    assert_eq!(live.ttl_ms(), Some(100));
    assert_eq!(live.poll_interval_ms(), Some(10));
    assert_eq!(live.remaining_ttl_ms(20), Some(90));
}
