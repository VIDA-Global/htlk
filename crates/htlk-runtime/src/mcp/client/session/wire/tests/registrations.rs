use super::*;

#[actix::test]
async fn only_valid_related_results_from_the_final_operation_retire_task_progress() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let reply = async |number, target, payload: &str| {
        let id = McpRequestId::Integer(number);
        let (mut request, mut receive) = pending(number);
        request.task_creation = number == 11;
        request.task_target = target;
        wire.pending.lock().unwrap().insert(id.clone(), request);
        let bytes = format!(r#"{{"jsonrpc":"2.0","id":{number},"result":{payload}}}"#);
        wire.route(bytes.as_bytes(), Some(&id), true).await.unwrap();
        assert_eq!(
            receive.try_recv().unwrap().delivery,
            McpDelivery::ResponseReceived
        );
    };
    let creation = r#"{"task":{"taskId":"live","status":"working","createdAt":"2026-01-01T00:00:00Z","lastUpdatedAt":"2026-01-01T00:00:00Z","ttl":null}}"#;
    reply(11, None, creation).await;
    let active = || {
        wire.task_progress
            .lock()
            .unwrap()
            .contains_key(&McpProgressToken::integer(11))
    };
    assert!(active());
    let result =
        r#"{"content":[],"_meta":{"io.modelcontextprotocol/related-task":{"taskId":"live"}}}"#;
    let invalid =
        r#"{"content":false,"_meta":{"io.modelcontextprotocol/related-task":{"taskId":"live"}}}"#;
    for (number, task, final_result, payload) in [
        (12, "live", false, result),
        (13, "live", true, invalid),
        (14, "live", true, r#"{"content":[]}"#),
        (15, "other", true, result),
    ] {
        reply(number, Some((task.into(), final_result)), payload).await;
        assert!(active());
    }
    reply(16, Some(("live".into(), true)), result).await;
    assert!(!active());
    wire.close().await;
}

#[actix::test]
async fn malformed_and_misassociated_replies_cannot_consume_a_sent_request() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let id = McpRequestId::Integer(7);
    let wrong = McpRequestId::Integer(8);
    let (request, mut receive) = pending(7);
    wire.pending.lock().unwrap().insert(id.clone(), request);
    for (payload, association, allowed) in [
        (r#""result":{}"#, &wrong, true),
        (r#""result":{}"#, &id, false),
        (r#""error":{"code":"1","message":"bad"}"#, &id, true),
        (r#""error":{"code":1,"message":false}"#, &id, true),
        (
            r#""result":{},"error":{"code":1,"message":"bad"}"#,
            &id,
            true,
        ),
        (r#""result":false"#, &id, true),
    ] {
        let bytes = format!(r#"{{"jsonrpc":"2.0","id":7,{payload}}}"#);
        assert_eq!(
            wire.route(bytes.as_bytes(), Some(association), allowed)
                .await
                .unwrap_err()
                .code(),
            FailureCode::McpProtocol
        );
        assert!(wire.pending.lock().unwrap().contains_key(&id));
    }
    wire.route(
        br#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"invalid"}}"#,
        Some(&id),
        true,
    )
    .await
    .unwrap();
    assert!(receive.try_recv().unwrap().result.unwrap().is_err());
    wire.close().await;
}

#[actix::test]
async fn inline_results_and_rpc_errors_never_install_task_progress() {
    let fixture = open().await;
    let wire = &fixture.wire;
    for (number, body) in [
        (8, r#""result":{"content":[]}"#),
        (9, r#""error":{"code":-32603,"message":"failed"}"#),
    ] {
        let id = McpRequestId::Integer(number);
        let (request, mut receiver) = pending(number);
        wire.pending.lock().unwrap().insert(id.clone(), request);
        let raw = format!(r#"{{"jsonrpc":"2.0","id":{number},{body}}}"#);
        wire.route(raw.as_bytes(), Some(&id), true).await.unwrap();
        let reply = receiver.try_recv().unwrap();
        assert_eq!(reply.request_id, Some(id));
        assert_eq!(reply.result.unwrap().is_ok(), number == 8);
        assert!(reply.task_registration.is_none());
        assert!(wire.task_progress.lock().unwrap().is_empty());
    }
    wire.close().await;
}

#[actix::test]
async fn ambiguous_envelopes_are_rejected_and_ignored_notifications_still_consume_capacity() {
    let f = open().await;
    let wire = &f.wire;
    for raw in [
        r#"{"jsonrpc":"2.0","method":"ping","id":1,"error":{}}"#,
        r#"{"jsonrpc":"2.0","method":"ping","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/custom","params":[]}"#,
    ] {
        assert_eq!(
            wire.route(raw.as_bytes(), None, false)
                .await
                .unwrap_err()
                .code(),
            FailureCode::McpProtocol
        );
    }
    let last = wire.config.limits.messages_per_session as u64 - 1;
    wire.received.store(last, Ordering::Relaxed);
    let completion=br#"{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"unknown"}}"#;
    wire.route(completion, None, false).await.unwrap();
    assert_eq!(
        wire.route(completion, None, false)
            .await
            .unwrap_err()
            .code(),
        FailureCode::McpProtocol
    );
    wire.close().await;
}

#[test]
fn interrupted_registration_preserves_the_correlated_reply_and_completed_side_effects() {
    let raw = br#"{ "task": {} }"#;
    let id = McpRequestId::Integer(42);
    for urls_pending in [true, false] {
        let (sender, mut receiver) = oneshot::channel();
        let reply = McpClientReply {
            task_registration: urls_pending.then_some(Ok(())),
            request_id: Some(id.clone()),
            delivery: McpDelivery::ResponseReceived,
            result: Ok(Ok(JsonDocument::new(raw, &Limits::default()).unwrap())),
            raw_result: Some(raw.to_vec()),
            url_interactions: (!urls_pending).then_some(Ok(vec![])),
            _reservation: None,
        };
        drop(ObservedReply {
            sender: Some(sender),
            reply: Some(reply),
            registering_urls: true,
            registering_tasks: true,
        });
        let saved = receiver.try_recv().unwrap();
        assert_eq!(saved.request_id, Some(id.clone()));
        assert_eq!(saved.delivery, McpDelivery::ResponseReceived);
        assert_eq!(saved.raw_result.unwrap(), raw);
        assert!(saved.result.unwrap().is_ok());
        let urls = saved.url_interactions.unwrap();
        let task = saved.task_registration.unwrap();
        if urls_pending {
            assert_eq!(urls.unwrap_err().code(), FailureCode::Cancelled);
            task.unwrap();
        } else {
            assert!(urls.unwrap().is_empty());
            assert_eq!(task.unwrap_err().code(), FailureCode::Cancelled);
        }
    }
}

#[actix::test]
async fn a_changed_implementation_version_cannot_replace_the_negotiated_identity() {
    let f = open().await;
    let init = f.wire.initialization.get().unwrap();
    let changed=JsonDocument::new(br#"{"protocolVersion":"2025-11-25","serverInfo":{"name":"fixture","version":"2"},"capabilities":{}}"#,&Limits::default()).unwrap();
    assert_eq!(
        f.wire.accept_identity(changed).unwrap_err().code(),
        FailureCode::McpIdentity
    );
    assert_eq!(f.wire.initialization.get().unwrap().digest(), init.digest());
    f.wire.close().await;
}
