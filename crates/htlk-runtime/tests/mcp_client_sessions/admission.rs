use super::*;
use htlk_runtime::{failure::FailureCode, mcp::McpRequest};

fn call() -> McpRequest {
    McpRequest {
        method: "tools/call".into(),
        params: document(r#"{"name":"raw"}"#).value().clone(),
        response_limits: Limits::default(),
        max_response_bytes: 4096,
        timeout_ms: 3000,
        cancellation_grace_ms: 100,
        cancellation: Arc::new(McpCancellation::new()),
        idempotency_key: None,
    }
}

async fn rejected(session: &McpClientSession, request: McpRequest, code: FailureCode) {
    let reply = session.invoke(request).await;
    assert_eq!(reply.delivery, McpDelivery::NotSent);
    assert_eq!(reply.result.unwrap_err().code(), code);
    assert!(reply.request_id.is_none());
    assert!(reply.raw_result.is_none());
}

#[actix::test]
async fn preflight_failures_preserve_the_last_correlatable_request_on_a_live_wire() {
    // One initialize and exactly one operation fit in this epoch.
    let client = client(
        None,
        McpClientLimits {
            pending_requests: 1,
            callbacks: 1,
            requests_per_session: 2,
            ..Default::default()
        },
    );
    let session = open(&client, "alice", 1).await;
    for method in ["", "notifications/cancelled", "initialize"] {
        rejected(
            &session,
            McpRequest {
                method: method.into(),
                ..call()
            },
            FailureCode::Input,
        )
        .await;
    }
    rejected(
        &session,
        McpRequest {
            params: Value::Null,
            ..call()
        },
        FailureCode::Input,
    )
    .await;
    let cancelled = call();
    cancelled.cancellation.cancel();
    rejected(&session, cancelled, FailureCode::Cancelled).await;
    for invalid in [0, i64::MAX as u64 + 1] {
        rejected(
            &session,
            McpRequest {
                timeout_ms: invalid,
                ..call()
            },
            FailureCode::Profile,
        )
        .await;
        rejected(
            &session,
            McpRequest {
                cancellation_grace_ms: invalid,
                ..call()
            },
            FailureCode::Profile,
        )
        .await;
    }
    let mut invalid = call();
    invalid.response_limits.max_depth = usize::MAX;
    rejected(&session, invalid, FailureCode::Profile).await;
    let reply = session.invoke(call()).await;
    assert_eq!(reply.delivery, McpDelivery::ResponseReceived);
    assert_eq!(reply.request_id, Some(McpRequestId::Integer(2)));
    assert_eq!(
        reply.result.unwrap().unwrap().value(),
        document(r#"{"content":[],"value":1,"text":"brace }"}"#).value()
    );
    rejected(&session, call(), FailureCode::McpTransport).await;
    client.shutdown().await.unwrap();
}
