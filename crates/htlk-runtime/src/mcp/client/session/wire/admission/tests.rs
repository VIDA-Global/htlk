use super::super::tests::{open, with_request_limit};
use super::*;
use crate::identity::{AttemptId, InvocationId, RunId, ScopeInstanceId};

fn ping(wire: &Wire) -> McpRequest {
    wire.default_request("ping", obj([]).unwrap(), Arc::new(McpCancellation::new()))
}

#[actix::test]
async fn only_a_sent_request_can_consume_one_exactly_correlated_response() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let mut exchange = wire
        .admit(
            &ping(wire),
            Authority {
                context: None,
                parent: None,
                task_key: None,
            },
        )
        .await
        .unwrap();
    let McpRequestId::Integer(id) = exchange.key else {
        panic!()
    };
    let response = |id: &str| format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{ "ok": true }}}}"#);
    let bytes = response(&id.to_string());
    let wrong = McpRequestId::Integer(id + 1);
    for (raw, associated, allowed) in [
        (bytes.clone(), None, true),
        (bytes.clone(), Some(&wrong), true),
        (bytes.clone(), None, false),
        (response("0"), None, true),
        (response(&(id + 1).to_string()), None, true),
        (response(&format!("\"{id}\"")), None, true),
    ] {
        assert_eq!(
            wire.route(raw.as_bytes(), associated, allowed)
                .await
                .unwrap_err()
                .code(),
            FailureCode::McpProtocol
        );
        assert!(wire.pending.lock().unwrap().contains_key(&exchange.key));
    }
    exchange.sent.store(true, Ordering::Release);
    wire.route(bytes.as_bytes(), Some(&exchange.key), true)
        .await
        .unwrap();
    let reply = exchange.receive.try_recv().unwrap();
    assert_eq!(reply.delivery, McpDelivery::ResponseReceived);
    assert_eq!(reply.request_id, Some(exchange.key));
    assert_eq!(reply.raw_result.unwrap(), br#"{ "ok": true }"#);
    wire.route(bytes.as_bytes(), None, true).await.unwrap();
    assert!(wire.pending.lock().unwrap().is_empty());
    rejected(wire.invoke(ping(wire)).await, FailureCode::McpTransport);
    wire.close().await;
}

fn rejected(reply: McpClientReply, code: FailureCode) {
    assert_eq!(reply.delivery, McpDelivery::NotSent);
    assert!(reply.request_id.is_none());
    assert!(reply.raw_result.is_none());
    assert_eq!(reply.result.err().unwrap().code(), code);
}

#[actix::test]
async fn invalid_deadlines_limits_and_cancellation_consume_no_rpc_ids() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let next = wire.next.load(Ordering::Relaxed);
    let reject_deadline = async |request: McpRequest| {
        assert_eq!(
            response_limits(&request).unwrap_err().code(),
            FailureCode::Profile
        );
        let reply = tokio::time::timeout(Duration::from_secs(2), wire.invoke(request))
            .await
            .expect("invalid deadline reached transport");
        rejected(reply, FailureCode::Profile);
    };
    for invalid in [0, i64::MAX as u64 + 1] {
        let mut request = ping(wire);
        request.timeout_ms = invalid;
        reject_deadline(request).await;
        let mut request = ping(wire);
        request.cancellation_grace_ms = invalid;
        reject_deadline(request).await;
    }
    let mut boundary = ping(wire);
    boundary.timeout_ms = i64::MAX as u64;
    boundary.max_response_bytes = 1024;
    let representable = std::time::Instant::now()
        .checked_add(Duration::from_millis(boundary.timeout_ms))
        .is_some();
    if representable {
        assert_eq!(response_limits(&boundary).unwrap().max_document_bytes, 1024);
    } else {
        reject_deadline(boundary).await;
    }
    let mut request = ping(wire);
    request.response_limits.max_depth = usize::MAX;
    rejected(wire.invoke(request).await, FailureCode::Profile);
    let request = ping(wire);
    request.cancellation.cancel();
    rejected(wire.invoke(request).await, FailureCode::Cancelled);
    wire.close().await;
    rejected(wire.invoke(ping(wire)).await, FailureCode::Cancelled);
    assert_eq!(wire.next.load(Ordering::Relaxed), next);
}

#[actix::test]
async fn even_the_correct_server_cannot_bind_a_run_attempt_to_a_host_session() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let limits = &wire.limits;
    let run_id = RunId::new("run".into(), limits).unwrap();
    let scope = ScopeInstanceId::root(&run_id, limits).unwrap();
    let invocation_id = InvocationId::new(scope, &"work".parse().unwrap(), limits).unwrap();
    let attempt_id = AttemptId::new(invocation_id, 1, limits).unwrap();
    let origin = McpOperationOrigin {
        run_id,
        invocation_id,
        attempt_id,
    };
    for server in [
        wire.server.digest(limits).unwrap(),
        Digest::from_bytes([1; 32]),
    ] {
        let context = McpAttemptContext {
            origin: origin.clone(),
            server,
            deadline_ms: 1000,
            labels: Default::default(),
            graph_attempt: None,
        };
        rejected(
            wire.invoke_context(ping(wire), Some(context)).await,
            FailureCode::McpIdentity,
        );
    }
    assert!(wire.pending.lock().unwrap().is_empty());
    wire.close().await;
}

#[actix::test]
async fn full_correlation_table_preserves_pending_delivery_evidence_through_shutdown() {
    let fixture = with_request_limit(4).await;
    let wire = &fixture.wire;
    let request = ping(wire);
    let admit = || {
        wire.admit(
            &request,
            Authority {
                context: None,
                parent: None,
                task_key: None,
            },
        )
    };
    let mut first = admit().await.unwrap();
    let mut second = admit().await.unwrap();
    assert_ne!(first.key, second.key);
    first.sent.store(true, Ordering::Release);
    assert_eq!(
        admit().await.err().unwrap().code(),
        FailureCode::McpTransport
    );
    assert_eq!(wire.pending.lock().unwrap().len(), 2);
    wire.close().await;
    let sent = first.receive.try_recv().unwrap();
    assert_eq!(sent.delivery, McpDelivery::PossiblySent);
    assert_eq!(sent.result.err().unwrap().code(), FailureCode::McpTransport);
    rejected(
        second.receive.try_recv().unwrap(),
        FailureCode::McpTransport,
    );
    assert!(wire.pending.lock().unwrap().is_empty());
}
