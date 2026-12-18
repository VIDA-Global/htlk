use super::super::super::tests::pending;
use super::*;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

const JSON: &str = "application/json; charset=utf-8";
const SSE: &str = "text/event-stream";
const REPLY: &str = r#"{"jsonrpc":"2.0","id":42,"result":{"ok":true}}"#;
const REQUEST: &[u8] = br#"{"jsonrpc":"2.0","method":"ping","id":42}"#;

async fn respond(listener: &TcpListener, status: &str, mime: &str, body: &str) -> String {
    let (stream, _) = listener.accept().await.unwrap();
    let mut io = BufReader::new(stream);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(io.read_line(&mut headers).await.unwrap(), 0);
    }
    if headers.starts_with("POST ") {
        let mut payload = vec![0; REQUEST.len()];
        io.read_exact(&mut payload).await.unwrap();
        assert_eq!(payload, REQUEST);
    }
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    io.write_all(response.as_bytes()).await.unwrap();
    headers.to_ascii_lowercase()
}

async fn exchange(
    wire: &Arc<Wire>,
    responses: &[(&str, &str, &str)],
) -> Result<(), RuntimeFailure> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = ServerIdentity::new(
        "test".into(),
        McpTransport::StreamableHttp,
        "fixture".into(),
        "1".into(),
        &wire.limits,
    )
    .unwrap();
    let http = Http::new(
        url,
        BTreeMap::new(),
        &wire.owner,
        &server,
        &wire.limits,
        None,
    )
    .unwrap();
    let peer = async {
        for (i, (status, mime, body)) in responses.iter().enumerate() {
            let headers = respond(&listener, status, mime, body).await;
            if i == 0 {
                assert!(headers.starts_with("post /mcp "));
                assert!(!headers.contains("last-event-id:"));
            } else {
                assert!(headers.starts_with("get /mcp "));
                assert!(headers.contains("\r\nlast-event-id: page-7\r\n"));
            }
        }
    };
    let sent = AtomicBool::new(false);
    let id = McpRequestId::Integer(42);
    let send = http.exchange(REQUEST, &id, wire, None, &sent);
    let ((), result) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(peer, send) })
            .await
            .unwrap();
    assert!(sent.load(Ordering::Acquire));
    result
}

#[actix::test]
async fn direct_json_and_resumed_events_deliver_one_correlated_result() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let event = format!("id: page-8\ndata: {REPLY}\n\n");
    for replies in [
        vec![("200 OK", JSON, REPLY)],
        vec![
            ("200 OK", SSE, "id: page-7\nretry: 1\ndata:\n\n"),
            ("200 OK", SSE, &event),
        ],
    ] {
        let id = McpRequestId::Integer(42);
        let (request, mut rx) = pending(42);
        wire.pending.lock().unwrap().insert(id.clone(), request);
        exchange(wire, &replies).await.unwrap();
        let reply = rx.try_recv().unwrap();
        assert_eq!(reply.request_id, Some(id));
        assert_eq!(
            reply.raw_result.as_deref(),
            Some(br#"{"ok":true}"#.as_slice())
        );
        assert!(wire.pending.lock().unwrap().is_empty());
    }
    wire.close().await;
}

#[actix::test]
async fn rejected_http_envelopes_never_resolve_the_pending_request() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let (request, mut rx) = pending(42);
    wire.pending
        .lock()
        .unwrap()
        .insert(McpRequestId::Integer(42), request);
    let invalid_retry = format!("id: bad\nretry: 9223372036854775808\ndata: {REPLY}\n\n");
    for (status, mime, body, code) in [
        ("500 Error", JSON, REPLY, FailureCode::McpTransport),
        ("200 OK", "text/plain", REPLY, FailureCode::McpProtocol),
        (
            "200 OK",
            SSE,
            invalid_retry.as_str(),
            FailureCode::McpProtocol,
        ),
        (
            "200 OK",
            SSE,
            "data: not-json\n\n",
            FailureCode::McpProtocol,
        ),
    ] {
        assert_eq!(
            exchange(wire, &[(status, mime, body)])
                .await
                .unwrap_err()
                .code(),
            code
        );
        assert!(matches!(
            rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }
    wire.close().await;
}
