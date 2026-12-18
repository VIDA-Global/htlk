use super::*;

#[test]
fn invalid_local_counters_cannot_be_sent_and_invalid_wire_counters_are_protocol_errors() {
    let limits = Limits::default();
    for (progress, total) in [
        (f64::NAN, None),
        (f64::INFINITY, None),
        (-0.25, None),
        (0., Some(f64::NAN)),
        (1., Some(f64::INFINITY)),
        (1., Some(0.5)),
    ] {
        let result = McpProgress::new(McpProgressToken::integer(0), progress, total, None, &limits);
        assert_eq!(result.unwrap_err().code(), FailureCode::Input);
    }
    for params in [
        r#"{"progressToken":0,"progress":-1}"#,
        r#"{"progressToken":0,"progress":2,"total":1}"#,
        r#"{"progressToken":0,"progress":0,"message":false}"#,
        r#"{"progressToken":false,"progress":0}"#,
    ] {
        let doc = JsonDocument::new(params.as_bytes(), &limits).unwrap();
        let wire = envelope("notifications/progress", doc.value().clone(), &limits).unwrap();
        assert_eq!(
            McpProgress::parse(&wire, &limits).unwrap_err().code(),
            FailureCode::McpProtocol
        );
    }
    assert_eq!(
        logging_level(&Value::Integer(1)).unwrap_err().code(),
        FailureCode::McpProtocol
    );
}

#[test]
fn rejected_updates_preserve_both_previous_counters_and_protected_text_stays_off_debug() {
    let limits = Limits::default();
    let token = McpProgressToken::string("private-token".into());
    let mut cursor = ProgressCursor::default();
    for (progress, total, accepted, known) in [
        (0., None, true, None),
        (0.5, Some(2.), true, Some(2.)),
        (0.5, Some(10.), false, None),
        (0.25, None, false, None),
        (1., Some(1.), false, None),
        (3., None, false, None),
        (1., None, true, Some(2.)),
        (2., Some(2.), true, Some(2.)),
        (3., Some(3.), true, Some(3.)),
    ] {
        let update = McpProgress::new(
            token.clone(),
            progress,
            total,
            Some("private-message".into()),
            &limits,
        )
        .unwrap();
        let wire = update.envelope(&limits).unwrap();
        let mut parsed = McpProgress::parse(&wire, &limits).unwrap();
        assert_eq!(parsed.message(), Some("private-message"));
        assert_eq!(parsed.token(), &token);
        assert_eq!(parsed.progress(), progress);
        assert_eq!(parsed.total(), total);
        assert!(!format!("{parsed:?}").contains("private-"));
        assert_eq!(cursor.admit(&mut parsed), accepted);
        if accepted {
            assert_eq!(parsed.total(), known);
        }
    }
}
