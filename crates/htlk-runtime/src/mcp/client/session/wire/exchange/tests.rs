use super::super::tests::open;
use super::*;

const RAW: &[u8] = br#"{ "content" : [] }"#;

fn correlated(queued: bool) -> Exchange {
    let (sender, receive) = oneshot::channel();
    let reply = McpClientReply::correlated(
        Ok(JsonDocument::new(RAW, &Limits::default()).unwrap()),
        Some(RAW.to_vec()),
    );
    let observed = if queued {
        sender.send(reply).unwrap();
        None
    } else {
        Some(reply)
    };
    Exchange {
        key: McpRequestId::Integer(7),
        bytes: vec![],
        sent: Arc::new(AtomicBool::new(true)),
        receive,
        observed,
        deadline: Instant::now(),
    }
}

fn preserved(wire: &Arc<Wire>, reply: McpClientReply, reason: McpSessionEnd) {
    assert_eq!(reply.delivery, McpDelivery::ResponseReceived);
    assert_eq!(reply.raw_result.as_deref(), Some(RAW));
    assert_eq!(wire.session().ended(), Some(reason));
}

#[actix::test]
async fn interrupted_completion_keeps_the_reply_and_retires_the_epoch() {
    for (failure, reason) in [
        (FailureCode::Cancelled, McpSessionEnd::Cancelled),
        (FailureCode::McpTimeout, McpSessionEnd::Transport),
    ] {
        for queued in [false, true] {
            let fixture = open().await;
            let wire = &fixture.wire;
            let reply = correlated(queued).finish(wire, Err(fail(failure)));
            preserved(wire, reply, reason);
            wire.close().await;
        }
    }
}

#[actix::test]
async fn trailing_frame_failure_cannot_overwrite_a_correlated_result() {
    for (queued, failure, reason) in [
        (true, FailureCode::McpProtocol, McpSessionEnd::Protocol),
        (false, FailureCode::McpProtocol, McpSessionEnd::Protocol),
        (false, FailureCode::McpTransport, McpSessionEnd::Transport),
    ] {
        let fixture = open().await;
        let wire = &fixture.wire;
        let mut exchange = correlated(queued);
        let reply = trailing_error(
            wire,
            fail(failure),
            exchange.observed,
            &mut exchange.receive,
        )
        .unwrap();
        preserved(wire, reply, reason);
        wire.close().await;
    }
}
