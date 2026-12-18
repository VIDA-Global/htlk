use super::super::tests::open;
use super::*;
use reqwest::Method;
mod exchange;

#[test]
fn only_transport_interruption_with_an_existing_event_id_is_resumable() {
    for cursor in [None, Some(String::new()), Some("event-7".into())] {
        for code in [
            FailureCode::McpTransport,
            FailureCode::McpProtocol,
            FailureCode::Policy,
            FailureCode::Cancelled,
        ] {
            let result = resumable(Err(fail(code)), &cursor);
            if code == FailureCode::McpTransport && cursor.as_deref() == Some("event-7") {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().code(), code);
            }
        }
    }
}

#[test]
fn deployment_queries_and_static_authorization_are_exclusive_to_static_endpoints() {
    let url = "https://example.org/mcp";
    for (endpoint, headers) in [
        ("https://example.org/mcp?deployment=a", BTreeMap::new()),
        (
            url,
            BTreeMap::from([("aUtHoRiZaTiOn".into(), "test".into())]),
        ),
    ] {
        assert_eq!(
            destination(endpoint, &headers, false).unwrap().as_str(),
            endpoint
        );
        assert_eq!(
            destination(endpoint, &headers, true).unwrap_err().code(),
            FailureCode::McpIdentity
        );
    }
    for name in [
        "Last-Event-ID",
        "MCP-session-ID",
        "Mcp-Protocol-Version",
        "ACCEPT",
        "Content-Type",
    ] {
        let headers = BTreeMap::from([(name.into(), "override".into())]);
        for authenticated in [true, false] {
            assert_eq!(
                destination(url, &headers, authenticated)
                    .unwrap_err()
                    .code(),
                FailureCode::McpIdentity
            );
        }
    }
}

struct Provider;

impl auth::McpCredentialProvider for Provider {
    fn authorization<'a>(
        &'a self,
        _: &'a auth::CredentialBinding,
        method: &'a Method,
        _: &'a reqwest::Url,
    ) -> auth::OAuthCredentialFuture<'a> {
        Box::pin(async move {
            match *method {
                Method::GET => std::future::pending().await,
                Method::DELETE => Err(auth::OAuthError::Limit),
                _ => Ok(None),
            }
        })
    }
}

#[actix::test]
async fn cancelled_gets_consume_stream_slots_and_report_the_exact_interrupted_rpc() {
    use auth::McpAuthenticationReason as Reason;
    let fixture = open().await;
    let wire = &fixture.wire;
    let server = ServerIdentity::new(
        "test".into(),
        McpTransport::StreamableHttp,
        "fixture".into(),
        "1".into(),
        &wire.limits,
    )
    .unwrap();
    let http = Http::new(
        "https://example.org/mcp".into(),
        BTreeMap::new(),
        &wire.owner,
        &server,
        &wire.limits,
        Some(Arc::new(Provider)),
    )
    .unwrap();
    let monitor = wire.config.authentication.subscribe();
    for n in 1..=2 {
        let id = McpRequestId::Integer(n);
        {
            let mut get = std::pin::pin!(http.get(None, wire, Some(&id)));
            std::future::poll_fn(|cx| {
                use std::future::Future;
                assert!(get.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
        }
        let event = monitor.borrow().clone().unwrap();
        assert_eq!(event.sequence, n as u64);
        assert_eq!(event.epoch, wire.epoch);
        assert_eq!(event.method, Method::GET);
        assert_eq!(event.request_id, Some(id));
        assert!(matches!(event.reason, Reason::AcquisitionInterrupted));
    }
    assert_eq!(
        http.get(None, wire, None).await.unwrap_err().code(),
        FailureCode::McpTransport
    );
    assert_eq!(monitor.borrow().as_ref().unwrap().sequence, 2);
    wire.stop.cancel();
    assert_eq!(
        http.request(Method::POST, wire, None)
            .await
            .unwrap_err()
            .code(),
        FailureCode::Cancelled
    );
    *http.session.lock().unwrap() = Some("session".into());
    http.close(wire).await;
    let event = monitor.borrow().clone().unwrap();
    assert_eq!(event.sequence, 3);
    assert_eq!(event.method, Method::DELETE);
    assert!(matches!(
        event.reason,
        Reason::Credential(auth::OAuthError::Limit)
    ));
    wire.close().await;
}
