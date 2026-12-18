//! Local admission must reject configuration and credential drift before network I/O.
use super::*;
mod metadata;

fn url(value: &str) -> Url {
    Url::parse(value).unwrap()
}

const ISSUER: &str = "https://issuer.invalid/";
const REDIRECT: &str = "https://client.invalid/return";
const RESOURCE: &str = "https://service.invalid/mcp";

fn binding(principal: &str) -> CredentialBinding {
    CredentialBinding::new("server".into(), principal.into(), url(RESOURCE)).unwrap()
}

#[test]
fn configuration_budgets_have_inclusive_finite_bounds() {
    let low = OAuthLimits {
        bytes: 1,
        timeout: Duration::from_nanos(1),
        discovery_requests: 1,
        challenges: 1,
        authorization_lifetime: Duration::from_nanos(1),
        allow_http_loopback: false,
        ..Default::default()
    };
    let high = OAuthLimits {
        bytes: 1 << 20,
        timeout: Duration::from_secs(300),
        discovery_requests: 16,
        challenges: 8,
        authorization_lifetime: Duration::from_secs(3600),
        allow_http_loopback: false,
        ..Default::default()
    };
    OAuthChallengeBudget::new(&low).unwrap();
    OAuthChallengeBudget::new(&high).unwrap();
    for limits in [
        OAuthLimits { bytes: 0, ..low },
        OAuthLimits {
            bytes: high.bytes + 1,
            ..high
        },
        OAuthLimits {
            discovery_requests: 0,
            ..low
        },
        OAuthLimits {
            discovery_requests: 17,
            ..high
        },
        OAuthLimits {
            challenges: 0,
            ..low
        },
        OAuthLimits {
            challenges: 9,
            ..high
        },
        OAuthLimits {
            timeout: Duration::ZERO,
            ..low
        },
        OAuthLimits {
            timeout: high.timeout + low.timeout,
            ..high
        },
        OAuthLimits {
            authorization_lifetime: Duration::ZERO,
            ..low
        },
        OAuthLimits {
            authorization_lifetime: high.authorization_lifetime + low.authorization_lifetime,
            ..high
        },
    ] {
        assert!(matches!(
            OAuthChallengeBudget::new(&limits),
            Err(OAuthError::Configuration)
        ));
    }
}

#[test]
fn identities_and_registration_secrets_are_bounded_by_utf8_bytes() {
    use OAuthClientAuthentication::{ClientSecretBasic, ClientSecretPost};
    let exact = "é".repeat(2048);
    let long = format!("{exact}a");
    let register =
        |id: &str, auth| OAuthRegistration::new(url(ISSUER), id.into(), url(REDIRECT), auth);
    CredentialBinding::new(exact.clone(), exact.clone(), url(RESOURCE)).unwrap();
    register(&exact, ClientSecretBasic(exact.clone())).unwrap();
    for invalid in ["", &long] {
        for (server, principal) in [(invalid, "person"), ("server", invalid)] {
            assert!(matches!(
                CredentialBinding::new(server.into(), principal.into(), url(RESOURCE)),
                Err(OAuthError::Configuration)
            ));
        }
        for secret in [
            ClientSecretBasic(invalid.into()),
            ClientSecretPost(invalid.into()),
        ] {
            assert!(matches!(
                register("app", secret),
                Err(OAuthError::Configuration)
            ));
        }
    }
    for id in ["", "app\n", &long] {
        assert!(matches!(
            register(id, OAuthClientAuthentication::None),
            Err(OAuthError::Configuration)
        ));
    }
}

#[test]
fn redirect_exception_is_limited_to_numeric_loopback_http() {
    let register = |issuer, redirect| {
        OAuthRegistration::new(
            url(issuer),
            "app".into(),
            url(redirect),
            OAuthClientAuthentication::None,
        )
    };
    for redirect in [
        "http://127.0.0.1:8000/callback",
        "http://[::1]/callback",
        REDIRECT,
    ] {
        register(ISSUER, redirect).unwrap();
    }
    for (issuer, redirect) in [
        ("file:///issuer", REDIRECT),
        ("https://issuer.invalid/?q", REDIRECT),
        (ISSUER, "file:///callback"),
        (ISSUER, "https://client.invalid/return?query"),
        (ISSUER, "https://client.invalid/return#fragment"),
        (ISSUER, "http://localhost/return"),
        (ISSUER, "http://client.invalid/return"),
        (ISSUER, "https://:pass@client.invalid/return"),
    ] {
        assert!(matches!(
            register(issuer, redirect),
            Err(OAuthError::Configuration)
        ));
    }
}

struct LocalOnly;
impl OAuthEndpointPolicy for LocalOnly {
    fn allows(&self, _: &CredentialBinding, kind: OAuthEndpointKind, endpoint: &Url) -> bool {
        assert!(matches!(kind, OAuthEndpointKind::Authorization));
        endpoint.host_str() == Some("issuer.invalid")
    }
}

fn client(bytes: usize) -> OAuthClient {
    let registration = OAuthRegistration::new(
        url(ISSUER),
        "app".into(),
        url(REDIRECT),
        OAuthClientAuthentication::None,
    )
    .unwrap();
    OAuthClient::new(
        binding("alice"),
        registration,
        Arc::new(LocalOnly),
        OAuthLimits {
            bytes,
            ..Default::default()
        },
    )
    .unwrap()
}

fn discovery() -> OAuthDiscovery {
    OAuthDiscovery {
        binding: binding("alice"),
        issuer: url(ISSUER),
        issuer_identifier: ISSUER.into(),
        authorization: url("https://issuer.invalid/authorize"),
        token: url("https://issuer.invalid/token"),
        scopes: None,
        refresh: true,
        issuer_in_callback: false,
        client_id: "app".into(),
    }
}

#[test]
fn restored_credentials_require_bounded_tokens_exact_scope_and_live_expiry() {
    let client = client(64);
    let restore = |access, refresh| {
        client.restore_tokens(access, refresh, None, Some(Duration::from_secs(60)))
    };
    let tokens = restore("a".repeat(64), Some("b".repeat(64))).unwrap();
    tokens
        .authorization(&binding("alice"), &url(RESOURCE))
        .unwrap();
    for (actor, destination) in [("bob", RESOURCE), ("alice", "https://service.invalid/")] {
        assert!(matches!(
            tokens.authorization(&binding(actor), &url(destination)),
            Err(OAuthError::Binding)
        ));
    }
    for invalid in [String::new(), "a".repeat(65), "bad\nvalue".into()] {
        assert!(matches!(
            restore(invalid.clone(), None),
            Err(OAuthError::Token)
        ));
        assert!(matches!(
            restore("a".into(), Some(invalid)),
            Err(OAuthError::Token)
        ));
    }
    for lifetime in [None, Some(Duration::ZERO)] {
        let old = client
            .restore_tokens("a".into(), None, None, lifetime)
            .unwrap();
        assert!(matches!(
            old.authorization(&binding("alice"), &url(RESOURCE)),
            Err(OAuthError::Expired)
        ));
    }
}

#[test]
fn challenge_repetition_and_scope_grammar_are_independent_of_server_diagnostics() {
    let mut budget = OAuthChallengeBudget::new(&OAuthLimits::default()).unwrap();
    let mut challenge = OAuthChallenge {
        metadata: Some(url(RESOURCE)),
        scopes: None,
        insufficient_scope: false,
    };
    budget.admit(&challenge).unwrap();
    assert_eq!(budget.admit(&challenge), Err(OAuthError::Limit));
    let scopes = parse_scopes("! #[]~ !", OAuthError::Challenge).unwrap();
    assert_eq!(scopes, ["!", "#[]~"]);
    challenge.scopes = Some(scopes);
    budget.admit(&challenge).unwrap();
    challenge.insufficient_scope = true;
    assert_eq!(budget.admit(&challenge), Err(OAuthError::Limit));
    for invalid in ["", "a  b", "a\\b", "a\"b", "é", "a\tb"] {
        assert_eq!(
            parse_scopes(invalid, OAuthError::Challenge),
            Err(OAuthError::Challenge)
        );
    }
}

fn entropy() -> OAuthEntropy {
    OAuthEntropy::new([1; 32], [2; 32]).unwrap()
}

fn challenge(status: StatusCode, value: &str) -> Result<Option<OAuthChallenge>, OAuthError> {
    let mut headers = HeaderMap::new();
    headers.insert("www-authenticate", HeaderValue::from_str(value).unwrap());
    OAuthChallenge::from_headers(status, &headers, &OAuthLimits::default())
}

#[test]
fn challenge_limit_counts_all_fields_and_empty_quoted_realms_do_not_hide_scope() {
    let mut headers = HeaderMap::new();
    let fields = [r#"Basic realm="a,b""#, r#"Bearer realm="""#, "scope=read"];
    for field in fields {
        headers.append("www-authenticate", HeaderValue::from_str(field).unwrap());
    }
    let size: usize = fields.iter().map(|s| s.len()).sum();
    let parse = |bytes| {
        let limits = OAuthLimits {
            bytes,
            ..Default::default()
        };
        OAuthChallenge::from_headers(StatusCode::UNAUTHORIZED, &headers, &limits)
    };
    assert!(matches!(parse(size - 1), Err(OAuthError::Limit)));
    for bytes in [size, size + 1] {
        let parsed = parse(bytes).unwrap().unwrap();
        assert_eq!(parsed.scopes().unwrap(), ["read"]);
    }
    for invalid in [
        r#"Basic realm="open, Bearer scope=read"#,
        r#"Bearer realm="ok"suffix"#,
    ] {
        assert!(matches!(
            challenge(StatusCode::UNAUTHORIZED, invalid),
            Err(OAuthError::Challenge)
        ));
    }
}

#[test]
fn splitting_a_challenge_across_fields_keeps_metadata_and_duplicate_detection() {
    let mut headers = HeaderMap::new();
    for field in [
        "Bearer realm=one",
        "scope=read",
        r#"resource_metadata="https://service.invalid/meta""#,
    ] {
        headers.append("www-authenticate", HeaderValue::from_str(field).unwrap());
    }
    let parse = |headers: &HeaderMap| {
        OAuthChallenge::from_headers(StatusCode::UNAUTHORIZED, headers, &OAuthLimits::default())
    };
    let parsed = parse(&headers).unwrap().unwrap();
    assert_eq!(parsed.scopes().unwrap(), ["read"]);
    assert_eq!(parsed.metadata, Some(url("https://service.invalid/meta")));
    headers.append("www-authenticate", HeaderValue::from_static("Scope=write"));
    assert!(matches!(parse(&headers), Err(OAuthError::Challenge)));
}

#[test]
fn bearer_fields_are_parsed_only_for_authentication_and_never_inherit_basic_parameters() {
    let denied = StatusCode::UNAUTHORIZED;
    assert!(
        challenge(StatusCode::OK, "Bearer invalid")
            .unwrap()
            .is_none()
    );
    assert!(
        challenge(StatusCode::FORBIDDEN, "Bearer error=invalid_token")
            .unwrap()
            .is_none()
    );
    let bare = challenge(denied, "Basic realm=first, scope=other, Bearer")
        .unwrap()
        .unwrap();
    assert_eq!(bare.scopes(), None);
    let header = r#"Bearer error=invalid_token, realm="a,b\"c", scope="read write""#;
    let parsed = challenge(denied, header).unwrap().unwrap();
    assert!(!parsed.is_insufficient_scope());
    assert_eq!(parsed.scopes().unwrap(), ["read", "write"]);
    for broken in [
        "Bearer, Bearer",
        "Bearer,",
        "Bearer: scope=x",
        "Bearer scope=",
        "Bearer scope=read write",
        "Bearer =read",
        "Bearer bad key=read",
        "Bearer scope=\"unclosed",
        "Bearer scope=\"value\"tail",
        "Bearer scope=x, SCOPE=y",
        "Bearer error=unknown",
        "Bearer scope=\"a\\\"b\"",
    ] {
        assert!(
            matches!(challenge(denied, broken), Err(OAuthError::Challenge)),
            "{broken}"
        );
    }
}

#[test]
fn authorization_urls_require_pinned_discovery_and_fresh_distinct_entropy() {
    for (state, verifier) in [(1, 1), (0, 1), (1, 0)] {
        assert!(matches!(
            OAuthEntropy::new([state; 32], [verifier; 32]),
            Err(OAuthError::Configuration)
        ));
    }
    let local = client(1024);
    for scopes in [None, Some(vec![])] {
        let pending = local
            .begin_authorization(
                OAuthDiscovery {
                    scopes,
                    ..discovery()
                },
                entropy(),
            )
            .unwrap();
        assert!(
            !pending
                .authorization_url()
                .query_pairs()
                .any(|(key, _)| key == "scope")
        );
    }
    for wrong in [
        OAuthDiscovery {
            binding: binding("bob"),
            ..discovery()
        },
        OAuthDiscovery {
            issuer: url("https://other.invalid/"),
            ..discovery()
        },
        OAuthDiscovery {
            client_id: "another".into(),
            ..discovery()
        },
    ] {
        assert!(matches!(
            local.begin_authorization(wrong, entropy()),
            Err(OAuthError::Binding)
        ));
    }
    assert!(matches!(
        client(64).begin_authorization(discovery(), entropy()),
        Err(OAuthError::Limit)
    ));
}

#[actix::test]
async fn stale_callbacks_and_cross_registration_refresh_never_reach_the_token_endpoint() {
    let local = client(1024);
    for expired in [false, true] {
        let mut pending = local.begin_authorization(discovery(), entropy()).unwrap();
        if expired {
            pending.expires = Instant::now();
        } else {
            pending.redirect = url("https://other.invalid/");
        }
        assert!(matches!(
            local.finish_authorization(pending, &url(REDIRECT)).await,
            Err(OAuthError::Callback)
        ));
    }
    let tokens = || {
        local
            .restore_tokens("a".into(), Some("b".into()), None, None)
            .unwrap()
    };
    for previous in [
        OAuthTokens {
            binding: binding("bob"),
            ..tokens()
        },
        OAuthTokens {
            issuer: url("https://other.invalid/"),
            ..tokens()
        },
        OAuthTokens {
            client_id: "another".into(),
            ..tokens()
        },
    ] {
        assert!(matches!(
            local.refresh(&discovery(), previous).await,
            Err(OAuthError::Binding)
        ));
    }
    let disabled = OAuthDiscovery {
        refresh: false,
        ..discovery()
    };
    assert!(matches!(
        local.refresh(&disabled, tokens()).await,
        Err(OAuthError::TokenRejected)
    ));
}
