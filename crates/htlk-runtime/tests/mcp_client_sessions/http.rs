use super::*;
use htlk_runtime::failure::FailureCode;

async fn rejected(url: String, headers: BTreeMap<String, String>) -> FailureCode {
    let client = client(None, McpClientLimits::default());
    let identity = ServerIdentity::new(
        "peer".into(),
        McpTransport::StreamableHttp,
        "peer".into(),
        "1".into(),
        &Limits::default(),
    )
    .unwrap();
    let result = client
        .open(
            owner("alice", 1),
            identity,
            McpEndpoint::Http { url, headers },
            Limits::default(),
            Arc::new(McpCancellation::new()),
        )
        .await;
    client.shutdown().await.unwrap();
    result
        .err()
        .expect("invalid HTTP session was exposed")
        .code()
}

#[actix::test]
async fn endpoint_authority_and_session_headers_are_checked_before_transport() {
    for url in [
        "file:///invalid",
        "http://user@127.0.0.1:1/",
        "http://:password@127.0.0.1:1/",
        "http://127.0.0.1:1/#fragment",
    ] {
        assert_eq!(
            rejected(url.into(), BTreeMap::new()).await,
            FailureCode::McpIdentity
        );
    }
    for name in [
        "Mcp-Session-Id",
        "MCP-Protocol-Version",
        "CONTENT-type",
        "Accept",
        "Last-Event-ID",
    ] {
        let headers = BTreeMap::from([(name.into(), "override".into())]);
        assert_eq!(
            rejected("http://127.0.0.1:1/mcp".into(), headers).await,
            FailureCode::McpIdentity
        );
    }
}

#[actix::test]
async fn only_initialization_can_establish_a_visible_session_and_acknowledgement_must_be_empty() {
    for mode in [
        "missing",
        "empty-session",
        "space-session",
        "late-session",
        "changed-session",
        "wrong-status",
        "ack-body",
    ] {
        let peer = HttpPeer::start(mode, "405");
        let url = format!("http://127.0.0.1:{}/mcp", peer.port);
        let headers = BTreeMap::from([("Authorization".into(), "Bearer fixture-secret".into())]);
        let expected = if mode == "missing" {
            FailureCode::McpTransport
        } else {
            FailureCode::McpProtocol
        };
        assert_eq!(rejected(url, headers).await, expected, "{mode}");
    }
}
