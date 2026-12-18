use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct ResourceOnly(Url);

#[test]
fn optional_issuer_does_not_make_a_mismatched_issuer_or_empty_code_acceptable() {
    let client = client(512);
    let pending = client.begin_authorization(discovery(), entropy()).unwrap();
    let callback = |query: &str| {
        client.callback(
            &pending,
            &url(&format!("{REDIRECT}?state={}&{query}", pending.state)),
        )
    };
    assert_eq!(callback("code=abc").unwrap(), "abc");
    for invalid in [
        "code=",
        "code=abc&iss=https://wrong.invalid",
        "code=a&code=b",
        "code=a&error=denied",
    ] {
        assert_eq!(callback(invalid), Err(OAuthError::Callback));
    }
    assert_eq!(callback("error=denied"), Err(OAuthError::Denied));
}

#[test]
fn malformed_bearer_parameters_do_not_supply_partial_authorization_scopes() {
    let parse = |field| challenge(StatusCode::UNAUTHORIZED, field);
    for field in [
        r#"Bearer =abc, scope=read"#,
        r#"Bearer invalid name=x, scope=read"#,
        r#"Bearer realm="closed"suffix, scope=read"#,
        r#"Bearer scope=read, realm="unfinished"#,
        r#"Bearer scope=read, realm="trailing\"#,
        r#"Bearer realm=a\b, scope=read"#,
    ] {
        assert!(
            matches!(parse(field), Err(OAuthError::Challenge)),
            "{field}"
        );
    }
    let valid = parse(r#"Bearer realm="x\", scope=write", scope=read"#)
        .unwrap()
        .unwrap();
    assert_eq!(valid.scopes().unwrap(), ["read"]);
}

#[test]
fn issuer_advertisement_requires_an_exact_callback_issuer_and_clean_code() {
    let client = client(512);
    let discovery = OAuthDiscovery {
        issuer_in_callback: true,
        ..discovery()
    };
    let pending = client.begin_authorization(discovery, entropy()).unwrap();
    let callback = |query: &str| url(&format!("{REDIRECT}?state={}&{query}", pending.state));
    let valid = format!("iss={ISSUER}&code=abc");
    assert_eq!(client.callback(&pending, &callback(&valid)).unwrap(), "abc");
    for query in [
        "code=abc".into(),
        "iss=https://issuer.invalid&code=abc".into(),
        format!("{valid}#fragment"),
        format!("{valid}%0A"),
        format!("{valid}{}", "x".repeat(512)),
    ] {
        assert_eq!(
            client.callback(&pending, &callback(&query)),
            Err(OAuthError::Callback)
        );
    }
}

impl OAuthEndpointPolicy for ResourceOnly {
    fn allows(&self, _: &CredentialBinding, kind: OAuthEndpointKind, endpoint: &Url) -> bool {
        matches!(kind, OAuthEndpointKind::ResourceMetadata) && endpoint == &self.0
    }
}

#[test]
fn discovery_preserves_issuer_paths_and_never_forwards_resource_queries() {
    let paths = |locations: Vec<Url>| {
        locations
            .into_iter()
            .map(|location| {
                assert!(location.query().is_none());
                location.path().to_owned()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        paths(resource_locations(&url(
            "https://service.invalid/?tenant=one"
        ))),
        ["/.well-known/oauth-protected-resource"]
    );
    assert_eq!(
        paths(issuer_locations(&url(ISSUER))),
        [
            "/.well-known/oauth-authorization-server",
            "/.well-known/openid-configuration"
        ]
    );
    assert_eq!(
        paths(issuer_locations(&url("https://issuer.invalid/tenant/"))),
        [
            "/.well-known/oauth-authorization-server/tenant",
            "/.well-known/openid-configuration/tenant",
            "/tenant/.well-known/openid-configuration",
        ]
    );
    assert_eq!(
        paths(resource_locations(&url(
            "https://service.invalid/mcp?key=private"
        ))),
        [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource"
        ]
    );
}

#[test]
fn loopback_opt_in_does_not_relax_url_size_or_admit_hostnames() {
    let mut client = client(128);
    let local = url("http://[::1]/");
    assert_eq!(client.secure(&local), Err(OAuthError::UntrustedEndpoint));
    client.limits.allow_http_loopback = true;
    client.secure(&local).unwrap();
    let mut exact = local.clone();
    exact.set_path(&"x".repeat(128 - local.as_str().len()));
    client.secure(&exact).unwrap();
    for denied in [
        url(&format!("{exact}x")),
        url("http://localhost/"),
        url("http://192.0.2.1/"),
    ] {
        assert_eq!(client.secure(&denied), Err(OAuthError::UntrustedEndpoint));
    }
}

async fn metadata(status: u16, mime: &str, body: &str) -> Result<JsonDocument, OAuthError> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = url(&format!(
        "http://{}/metadata",
        listener.local_addr().unwrap()
    ));
    let mut client = client(256);
    client.limits.allow_http_loopback = true;
    client.policy = Arc::new(ResourceOnly(endpoint.clone()));
    let serve = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
        }
        assert!(request.starts_with("GET /metadata HTTP/1.1\r\n"));
        let response = format!(
            "HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut remaining = 2;
    let fetch = client.first_document(
        vec![endpoint.clone(), endpoint],
        OAuthEndpointKind::ResourceMetadata,
        deadline,
        &mut remaining,
    );
    let ((), result) =
        tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(serve, fetch) })
            .await
            .unwrap();
    assert_eq!(remaining, 1);
    result
}

#[actix::test]
async fn invalid_metadata_is_terminal_even_when_another_location_is_available() {
    let mime = "application/json";
    let exact = format!("{{}}{}", " ".repeat(254));
    let document = metadata(200, "Application/JSON; charset=utf-8", &exact)
        .await
        .unwrap();
    assert!(matches!(document.value(),Value::Map(map) if map.is_empty()));
    for (status, kind, body, error) in [
        (500, mime, "{}", OAuthError::Metadata),
        (302, mime, "{}", OAuthError::Redirect),
        (200, "text/html", "{}", OAuthError::Metadata),
        (200, mime, "{", OAuthError::Metadata),
        (200, mime, &format!("{exact} "), OAuthError::Limit),
    ] {
        assert_eq!(metadata(status, kind, body).await.unwrap_err(), error);
    }
}
