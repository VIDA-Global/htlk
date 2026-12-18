use super::*;

#[actix::test]
async fn receiver_reserves_space_for_association_before_admitting_work() {
    let f = Fixture::new().await;
    let id = f.receive(1, "elicitation/create").await;
    let timing = McpReceivedTaskTiming {
        default_ttl_ms: 1,
        maximum_ttl_ms: 2,
        poll_interval_ms: 1,
    };
    let bytes = f.store.config.limits.max_document_bytes;
    let create = |size, now| {
        let budget = McpReceivedTaskLimits::new(1, 1, timing, size, size + 1024).unwrap();
        f.store
            .create_mcp_received_task(&f.owner, f.source, id, now, budget)
    };
    for size in [bytes / 8 + 255, bytes / 4 + 1] {
        assert!(matches!(create(size, 10).await, Err(StoreError::Invalid)));
    }
    let task = create(bytes / 4, 10).await.unwrap();
    assert_eq!(task.result_capacity, bytes / 4);
    let same = create(bytes / 8 + 256, 10).await.unwrap();
    assert_eq!(same.task_id(), task.task_id());
    assert_eq!(same.result_capacity, task.result_capacity);
    let second = f.receive(2, "elicitation/create").await;
    let budget = McpReceivedTaskLimits::new(2, 2, timing, bytes / 4, bytes).unwrap();
    assert!(matches!(
        f.store
            .create_mcp_received_task(&f.owner, f.source, second, 900, budget)
            .await,
        Err(StoreError::Terminal)
    ));
}

#[actix::test]
async fn checkpoint_reads_validate_receiver_clock_and_capacity_even_if_sql_constraints_were_bypassed()
 {
    let f = Fixture::new().await;
    let task = f.task(1).await;
    let read = || {
        f.store.mcp_received_task(
            &f.owner,
            f.source.session,
            f.source.server,
            task.task_id(),
            20,
        )
    };
    let change = async |created: i64, updated: i64, ttl: i64, poll: i64, capacity: i64| {
        f.store.connection.call(move |db| {
            db.execute_batch("PRAGMA ignore_check_constraints=ON")?;
            db.execute("UPDATE mcp_received_tasks SET created_ms=?1,updated_ms=?2,expires_ms=?1+?3,ttl_ms=?3,poll_interval_ms=?4,result_capacity=?5",
                params![created,updated,ttl,poll,capacity])
        }).await.unwrap();
    };
    let last = 253_402_300_799_999;
    let ceiling = (f.store.config.limits.max_document_bytes / 4) as i64;
    for (created, updated, ttl, poll, capacity) in [
        (-1, 10, 100, 1, ceiling),
        (10, 9, 100, 1, ceiling),
        (10, last + 1, 100, 1, ceiling),
        (10, 10, last - 9, 1, ceiling),
        (10, 10, 100, 0, ceiling),
        (10, 10, 100, 1, ceiling + 1),
    ] {
        change(created, updated, ttl, poll, capacity).await;
        assert!(matches!(read().await, Err(StoreError::Corrupt)));
    }
    change(0, last, last, 1, ceiling).await;
    let restored = read().await.unwrap();
    assert_eq!(restored.expires_ms(), last);
    assert_eq!(restored.task_id(), task.task_id());
}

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
