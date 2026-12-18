use super::*;

#[cfg(feature = "sqlite")]
mod durable;

fn context(wire: &Wire, id: i64) -> McpInteractionContext {
    McpInteractionContext {
        work: None,
        progress: None,
        labels: Default::default(),
        owner: wire.owner.clone(),
        server: wire.server.clone(),
        epoch: wire.epoch,
        interaction_id: Digest::from_bytes([id as u8; 32]),
        request_id: McpRequestId::Integer(id),
        originating_request_id: None,
        depth: 1,
        origin: None,
        attribution: McpAttribution::Session,
        task_id: None,
        parent_interaction: None,
        deadline_ms: 1000,
        cancellation: Arc::new(McpCancellation::new()),
    }
}

fn request(id: i64, token: i64) -> JsonDocument {
    document(&format!(
        r#"{{"jsonrpc":"2.0","method":"roots/list","id":{id},"params":{{"_meta":{{"progressToken":{token}}}}}}}"#
    ))
}

#[actix::test]
async fn duplicate_tokens_and_full_capacity_do_not_replace_live_reporters() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let install = |id, token| wire.progress_reporter(&request(id, token), &context(wire, id));
    let reporter = install(1, 7).unwrap().unwrap();
    assert_eq!(
        install(2, 7).err().unwrap().code(),
        FailureCode::McpProtocol
    );
    install(2, 8).unwrap().unwrap();
    assert_eq!(install(3, 9).err().unwrap().code(), FailureCode::Budget);
    assert_eq!(reporter.token(), &McpProgressToken::integer(7));
    wire.clear_progress(&McpRequestId::Integer(1));
    install(3, 7).unwrap().unwrap();
    let update = McpProgress::new(reporter.token().clone(), 1.0, None, None, &wire.limits).unwrap();
    let reply = reporter.report(update).await.unwrap();
    assert_eq!(reply.delivery, McpDelivery::NotSent);
    assert_eq!(reply.result.unwrap_err().code(), FailureCode::Fenced);
    wire.close().await;
}

#[actix::test]
async fn request_digest_is_checked_before_progress_can_reach_the_persistence_boundary() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let context = context(wire, 1);
    let request = request(1, 7);
    let reporter = wire.progress_reporter(&request, &context).unwrap().unwrap();
    let update = McpProgress::new(reporter.token().clone(), 1.0, None, None, &wire.limits).unwrap();
    for (digest, code) in [
        (Digest::from_bytes([9; 32]), FailureCode::Fenced),
        (request.digest(), FailureCode::Profile),
    ] {
        wire.incoming.lock().unwrap().insert(
            context.request_id.clone(),
            (digest, context.cancellation.clone()),
        );
        let reply = reporter.report(update.clone()).await.unwrap();
        assert_eq!(reply.delivery, McpDelivery::NotSent);
        assert_eq!(reply.result.unwrap_err().code(), code);
    }
    wire.close().await;
    assert_eq!(
        reporter.report(update).await.err().unwrap().code(),
        FailureCode::Cancelled
    );
}
