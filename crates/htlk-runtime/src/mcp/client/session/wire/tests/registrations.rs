use super::*;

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
