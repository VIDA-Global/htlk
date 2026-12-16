//! Exercise the durable API directly, independently of client-side validation.
use super::*;

fn source(session: &McpStoredSession) -> McpReceiverSession {
    McpReceiverSession {
        session: session.id,
        server: session.server,
    }
}

#[actix::test]
async fn rejected_associations_leave_the_only_result_reservation_available() {
    let f = Fixture::new(1, 1).await;
    let pending = f
        .receive(&request("1", "sampling/createMessage", Some("{}")), 900)
        .await;
    let other = f
        .first
        .open_mcp_epoch(&f.owner, hash_bytes(b"other"), 20)
        .await
        .unwrap();
    let create = |session, budget| {
        f.second
            .create_mcp_received_task(&f.owner, session, pending.id, 21, budget)
    };
    assert_eq!(
        create(source(&other), quota(1, 1)).await.unwrap_err(),
        StoreError::Fenced
    );
    for bytes in [8447, 16385] {
        let bad = McpReceivedTaskLimits::new(
            1,
            1,
            McpReceivedTaskTiming {
                default_ttl_ms: 100,
                maximum_ttl_ms: 100,
                poll_interval_ms: 1,
            },
            bytes,
            65536,
        )
        .unwrap();
        assert_eq!(
            create(source(&f.session), bad).await.unwrap_err(),
            StoreError::Invalid
        );
    }
    let accepted = create(source(&f.session), quota(1, 1)).await.unwrap();
    assert_eq!(accepted.interaction_id(), pending.id);
    assert_eq!(accepted.ttl_ms(), 500);
    assert_eq!(
        f.first.mcp_owner_usage(&f.owner).await.unwrap().calls_spent,
        0
    );
}

#[actix::test]
async fn task_association_must_precede_both_work_intent_and_interaction_deadline() {
    let f = Fixture::new(2, 2).await;
    let pending = f
        .receive(&request("1", "sampling/createMessage", Some("{}")), 30)
        .await;
    let started = f
        .receive(&request("2", "elicitation/create", Some("{}")), 900)
        .await;
    f.first
        .begin_mcp_work(&f.owner, started.id, 21, 2, 2)
        .await
        .unwrap();
    for id in [started.id, pending.id] {
        let result = f
            .second
            .create_mcp_received_task(&f.owner, source(&f.session), id, 30, quota(2, 2))
            .await;
        assert_eq!(result.unwrap_err(), StoreError::Terminal);
    }
    let usage = f.first.mcp_owner_usage(&f.owner).await.unwrap();
    assert_eq!((usage.calls_spent, usage.outstanding), (1, 1));
    let page = f
        .first
        .mcp_received_tasks(&f.owner, source(&f.session), None, 2, 30)
        .await
        .unwrap();
    assert!(page.tasks.is_empty());
}

async fn cancel(f: &Fixture, request: &JsonDocument) -> Result<McpReceivedTask, StoreError> {
    f.second
        .cancel_mcp_received_task_request(&f.owner, f.session.id, f.session.server, request, 21)
        .await
}

#[actix::test]
async fn invalid_cancellation_cannot_consume_an_rpc_identity_or_change_the_target() {
    let f = Fixture::new(2, 2).await;
    let (_, first) = f
        .accept(&request("1", "sampling/createMessage", Some("{}")), 900)
        .await;
    let (_, second) = f
        .accept(&request("2", "sampling/createMessage", Some("{}")), 900)
        .await;
    for fields in [
        r#""method":"tasks/cancel""#,
        r#""jsonrpc":"2.0","method":"tasks/get""#,
        r#""jsonrpc":"2.0","method":"tasks/cancel","result":null"#,
        r#""jsonrpc":"2.0","method":"tasks/cancel","error":null"#,
    ] {
        let malformed = doc(&format!(
            r#"{{{fields},"id":3,"params":{{"taskId":"{}"}}}}"#,
            first.task_id()
        ));
        assert_eq!(
            cancel(&f, &malformed).await.unwrap_err(),
            StoreError::Invalid
        );
    }
    let bad_id = doc(r#"{"jsonrpc":"2.0","method":"tasks/cancel","id":3,"params":{"taskId":1}}"#);
    assert_eq!(cancel(&f, &bad_id).await.unwrap_err(), StoreError::Invalid);
    let valid = control("3", "tasks/cancel", first.task_id());
    assert_eq!(
        cancel(&f, &valid).await.unwrap().status(),
        McpReceivedTaskStatus::Cancelled
    );
    let changed = control("3", "tasks/cancel", second.task_id());
    assert_eq!(
        cancel(&f, &changed).await.unwrap_err(),
        StoreError::IdempotencyConflict
    );
    let intact = f
        .first
        .mcp_received_task(
            &f.owner,
            f.session.id,
            f.session.server,
            second.task_id(),
            22,
        )
        .await
        .unwrap();
    assert_eq!(intact.status(), McpReceivedTaskStatus::Working);
    let replay = f
        .first
        .mcp_received_task_cancel_receipt(&f.owner, f.session.id, f.session.server, &valid, 600)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replay.task_id(), first.task_id());
    assert_eq!(replay.status(), McpReceivedTaskStatus::Cancelled);
}
