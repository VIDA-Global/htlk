use super::*;

const ISSUER: &str = "https://issuer.invalid/";
const RESOURCE: &str = "https://service.invalid/mcp";

struct Pinned;

impl OAuthEndpointPolicy for Pinned {
    fn allows(&self, _: &CredentialBinding, _: OAuthEndpointKind, url: &Url) -> bool {
        url.host_str() == Some("issuer.invalid")
    }
}

fn client(auth: OAuthClientAuthentication) -> OAuthClient {
    let binding = CredentialBinding::new(
        "peer".into(),
        "person".into(),
        Url::parse(RESOURCE).unwrap(),
    )
    .unwrap();
    let registration = OAuthRegistration::new(
        Url::parse(ISSUER).unwrap(),
        "app".into(),
        Url::parse("https://client.invalid/cb").unwrap(),
        auth,
    )
    .unwrap();
    OAuthClient::new(
        binding,
        registration,
        Arc::new(Pinned),
        OAuthLimits::default(),
    )
    .unwrap()
}

fn fields(raw: &str) -> Map {
    let doc = JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap();
    object(doc.value(), OAuthError::Metadata).unwrap().clone()
}

#[test]
fn issuer_lists_are_bounded_and_exact_metadata_spelling_is_preserved() {
    let client = client(OAuthClientAuthentication::None);
    for count in [0, 1, 16, 17] {
        let mut issuers: Vec<_> = (0..count)
            .map(|i| format!("\"https://other{i}.invalid\""))
            .collect();
        if let Some(last) = issuers.last_mut() {
            *last = "\"https://issuer.invalid\"".into();
        }
        let resource = fields(&format!(
            r#"{{"resource":"{RESOURCE}","authorization_servers":[{}]}}"#,
            issuers.join(",")
        ));
        let result = client.resource_issuer(&resource);
        if matches!(count, 1 | 16) {
            assert_eq!(result.unwrap(), "https://issuer.invalid");
        } else {
            assert_eq!(result.unwrap_err(), OAuthError::Metadata);
        }
    }
}

#[test]
fn discovery_requires_the_registered_flow_and_never_accepts_prebound_parameters() {
    let basic = client(OAuthClientAuthentication::ClientSecretBasic(
        "private".into(),
    ));
    let public = client(OAuthClientAuthentication::None);
    let valid = r#"{"issuer":"https://issuer.invalid/","authorization_endpoint":"https://issuer.invalid/start?theme=dark","token_endpoint":"https://issuer.invalid/token","code_challenge_methods_supported":["S256"],"response_types_supported":["code"],"grant_types_supported":["authorization_code"]}"#;
    let server = |raw: &str| basic.server(&fields(raw), ISSUER.into(), None);
    let accepted = server(valid).unwrap();
    assert!(!accepted.refresh);
    assert_eq!(accepted.authorization.query(), Some("theme=dark"));
    assert!(matches!(
        public.server(&fields(valid), ISSUER.into(), None),
        Err(OAuthError::Metadata)
    ));
    assert!(matches!(
        basic.server(&fields(valid), "https://issuer.invalid".into(), None),
        Err(OAuthError::Metadata)
    ));
    for (before, after) in [
        ("S256", "plain"),
        ("\"code\"", "\"token\""),
        ("authorization_code", "refresh_token"),
        ("theme", "%73tate"),
        ("theme", "client_id"),
        ("theme", "redirect_uri"),
        ("theme", "response_type"),
        ("theme", "code_challenge"),
        ("theme", "code_challenge_method"),
        ("theme", "resource"),
        ("theme", "scope"),
    ] {
        assert!(
            matches!(
                server(&valid.replace(before, after)),
                Err(OAuthError::Metadata)
            ),
            "{after}"
        );
    }
    for endpoint in [
        "http://issuer.invalid/token",
        "https://other.invalid/token",
        "file:///token",
    ] {
        assert!(matches!(
            server(&valid.replace("https://issuer.invalid/token", endpoint)),
            Err(OAuthError::UntrustedEndpoint)
        ));
    }
}
