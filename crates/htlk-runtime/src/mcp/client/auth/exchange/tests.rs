//! Response validation precedes granting access and inheriting refresh state.
use super::*;

fn fields(text: &str) -> Map {
    let doc = JsonDocument::new(text.as_bytes(), &Limits::default()).unwrap();
    object(doc.value(), OAuthError::Token).unwrap().clone()
}

#[test]
fn token_status_and_grant_rejection_are_not_interchangeable() {
    let rejected = fields(r#"{"error":"invalid_grant","token_type":"Bearer"}"#);
    let other = fields(r#"{"error":"invalid_request"}"#);
    let bad = StatusCode::BAD_REQUEST;
    assert_eq!(
        check_status(bad, &rejected, true),
        Err(OAuthError::RefreshRejected)
    );
    assert_eq!(
        check_status(bad, &rejected, false),
        Err(OAuthError::TokenRejected)
    );
    assert_eq!(
        check_status(bad, &other, true),
        Err(OAuthError::TokenRejected)
    );
    assert_eq!(
        check_status(StatusCode::OK, &rejected, false),
        Err(OAuthError::Token)
    );
    let wrong = fields(r#"{"token_type":"Basic"}"#);
    assert_eq!(
        check_status(StatusCode::OK, &wrong, false),
        Err(OAuthError::Token)
    );
    let valid = fields(r#"{"token_type":"bEaReR"}"#);
    check_status(StatusCode::OK, &valid, false).unwrap();
}

#[test]
fn invalid_token_fields_and_lifetimes_never_become_usable_credentials() {
    for text in [
        r#"{"access_token":"a b"}"#,
        r#"{"access_token":"a","refresh_token":""}"#,
        r#"{"access_token":"a","refresh_token":"x\ny"}"#,
        r#"{"access_token":"a","refresh_token":true}"#,
    ] {
        assert!(matches!(credentials(&fields(text)), Err(OAuthError::Token)));
    }
    assert_eq!(lifetime(&fields("{}")), Ok(None));
    assert_eq!(
        lifetime(&fields(r#"{"expires_in":0}"#)),
        Ok(Some(Duration::ZERO))
    );
    for number in ["-1", "1.5", "null", "\"1\""] {
        let input = fields(&format!(r#"{{"expires_in":{number}}}"#));
        assert_eq!(lifetime(&input), Err(OAuthError::Token));
    }
}

#[test]
fn omitted_scopes_inherit_but_explicit_grants_cannot_widen_the_request() {
    let requested = Some(vec!["read".into(), "write".into()]);
    assert_eq!(
        granted_scopes(&fields("{}"), &requested).unwrap(),
        requested
    );
    let narrow = fields(r#"{"scope":"read"}"#);
    assert_eq!(
        granted_scopes(&narrow, &requested).unwrap(),
        Some(vec!["read".into()])
    );
    let wider = fields(r#"{"scope":"read admin"}"#);
    assert_eq!(granted_scopes(&wider, &requested), Err(OAuthError::Token));
    assert_eq!(
        granted_scopes(&wider, &None).unwrap(),
        Some(vec!["read".into(), "admin".into()])
    );
}

#[test]
fn token_request_limit_counts_form_encoding_and_separators() {
    let input = vec![("a", " +".into()), ("b", "é".into())];
    let expected = "a=+%2B&b=%C3%A9";
    assert_eq!(form(input.clone(), expected.len()).unwrap(), expected);
    assert_eq!(form(input, expected.len() - 1), Err(OAuthError::Limit));
}
