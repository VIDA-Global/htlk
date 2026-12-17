//! Exercise the durable API directly, independently of client-side validation.
use super::*;

#[actix::test]
async fn work_cancellation_preserves_task_identity_and_reserved_calls() {
    let f = Fixture::new(2, 2).await;
    let limits = quota(2, 2);
    let method = "sampling/createMessage";
    let first = f.accept(&request("1", method, Some("{}")), 900).await;
    let second = f.accept(&request("2", method, Some("{}")), 900).await;
    for (id, (work, task)) in [("1", first), ("2", second)] {
        assert_eq!(task.session(), f.session.id);
        assert_eq!(task.server(), f.session.server);
        assert_eq!(task.method(), method);
        assert_eq!(task.ttl_ms(), limits.default_ttl_ms());
        assert!(task.ttl_ms() <= limits.maximum_ttl_ms());
        assert_eq!(
            field(
                &task.protocol_task(&representation()).unwrap(),
                "pollInterval"
            ),
            &Value::Integer(limits.poll_interval_ms() as i64)
        );
        f.first
            .begin_mcp_work(&f.owner, work.id, 20, 2, 2)
            .await
            .unwrap();
        f.first
            .cancel_mcp_work(&f.owner, work.id, 20)
            .await
            .unwrap();
        let source = if id == "2" {
            let raw = format!(
                r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32800,"message":"private-cancellation"}}}}"#
            );
            let recorded = f
                .first
                .record_mcp_cancelled_reply(&f.owner, work.id, raw.into_bytes(), 20)
                .await
                .unwrap();
            assert!(recorded.reply_digest.is_some());
            recorded.reply_digest
        } else {
            None
        };
        let read = |now| {
            f.second.mcp_received_task(
                &f.owner,
                f.session.id,
                f.session.server,
                task.task_id(),
                now,
            )
        };
        let saved = read(20).await.unwrap();
        assert_eq!(saved.status(), McpReceivedTaskStatus::Cancelled);
        let error = saved.result().unwrap();
        assert!(error.is_error());
        assert_eq!(error.source_reply_digest(), source);
        assert_eq!(field(error.payload(), "code"), &Value::Integer(-32800));
        assert!(!format!("{saved:?} {error:?}").contains("private-cancellation"));
        assert_eq!(
            read(20).await.unwrap().result().unwrap().payload().digest(),
            error.payload().digest()
        );
    }
    let usage = f.first.mcp_owner_usage(&f.owner).await.unwrap();
    assert_eq!((usage.calls_spent, usage.outstanding), (2, 2));
}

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
