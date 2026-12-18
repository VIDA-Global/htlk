use super::*;

const REQUEST: &str = r#"{"mode":"url","message":"protected","url":"https://example.org/private","elicitationId":"first","_meta":{}}"#;
const COMPLETE: &str = r#"{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"first"}}"#;

fn json(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

fn error(requests: &str) -> McpRpcError {
    let raw =
        format!(r#"{{"code":-32042,"message":"required","data":{{"elicitations":[{requests}]}}}}"#);
    McpRpcError::from_bytes(raw.as_bytes(), &Limits::default()).unwrap()
}

#[test]
fn required_urls_are_admitted_as_one_bounded_list_with_original_error_bytes() {
    let pair = |second: &str| error(&format!("{REQUEST},{second}"));
    let rpc = pair(&REQUEST.replace("first", "second"));
    let mut limits = Limits {
        max_document_bytes: rpc.as_bytes().len(),
        ..Default::default()
    };
    let parsed = McpUrlRequiredError::parse(&rpc, 2, &limits)
        .unwrap()
        .unwrap();
    assert_eq!(parsed.error().as_bytes(), rpc.as_bytes());
    let ids: Vec<_> = parsed
        .interactions()
        .iter()
        .map(McpUrlRequest::elicitation_id)
        .collect();
    assert_eq!(ids, ["first", "second"]);
    for count in [0, 1] {
        assert_eq!(
            McpUrlRequiredError::parse(&rpc, count, &limits)
                .unwrap_err()
                .code(),
            FailureCode::McpProtocol
        );
    }
    limits.max_document_bytes -= 1;
    assert!(McpUrlRequiredError::parse(&rpc, 2, &limits).is_err());
    for invalid in [
        pair(REQUEST),
        pair(&REQUEST.replace("first", "second").replace("{}", "[]")),
    ] {
        assert_eq!(
            McpUrlRequiredError::parse(&invalid, 2, &Limits::default())
                .unwrap_err()
                .code(),
            FailureCode::McpProtocol
        );
    }
    let other = McpRpcError::from_bytes(
        br#"{"code":-32000,"message":"other","data":false}"#,
        &Limits::default(),
    )
    .unwrap();
    assert!(
        McpUrlRequiredError::parse(&other, 0, &limits)
            .unwrap()
            .is_none()
    );
}

#[test]
fn completion_requires_a_notification_and_never_substitutes_for_consent() {
    let complete = json(COMPLETE);
    assert_eq!(validate_url_completion(&complete).unwrap(), "first");
    assert!(McpUrlConsent::from_result(&complete).is_err());
    for invalid in [
        COMPLETE.replace("2.0", "1.0"),
        COMPLETE.replace("complete", "cancelled"),
        COMPLETE.replacen('{', r#"{"id":null,"#, 1),
        COMPLETE.replacen('{', r#"{"result":null,"#, 1),
        COMPLETE.replacen('{', r#"{"error":null,"#, 1),
    ] {
        assert_eq!(
            validate_url_completion(&json(&invalid)).unwrap_err().code(),
            FailureCode::McpProtocol
        );
    }
    for extra in [r#""_meta":false"#, r#""content":null"#] {
        let consent = json(&format!(r#"{{"action":"accept",{extra}}}"#));
        assert_eq!(
            McpUrlConsent::from_result(&consent).unwrap_err().code(),
            FailureCode::McpProtocol
        );
    }
    let consent = json(r#"{"action":"accept","_meta":{}}"#);
    assert_eq!(
        McpUrlConsent::from_result(&consent).unwrap(),
        McpUrlConsent::Accepted
    );
    assert!(validate_url_completion(&consent).is_err());
}
