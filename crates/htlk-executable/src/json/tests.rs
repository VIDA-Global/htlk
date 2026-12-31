use super::*;

#[test]
fn measured_native_values_match_normalized_json_and_limits() {
    let limits = Limits::default();
    let nested = JsonDocument::new(br#"{"a":[1,0.125,"line\n",null]}"#, &limits).unwrap();
    for value in [
        nested.value().clone(),
        Value::Integer(i64::MAX),
        Value::Bytes(vec![0]),
        Value::Float(FiniteFloat::new(-2.0).unwrap()),
    ] {
        for max_document_bytes in [1, 23, 100] {
            let limits = Limits {
                max_document_bytes,
                ..Limits::default()
            };
            assert_eq!(
                JsonDocument::encoded_len(&value, &limits),
                JsonDocument::from_value(&value, &limits).map(|v| v.as_bytes().len())
            );
        }
    }
}

#[test]
fn pointer_escape_errors_use_absolute_utf8_byte_offsets() {
    let limits = Limits::default();
    assert_eq!(
        JsonPointer::new("/root/π~2", &limits),
        Err(JsonPointerError::InvalidSyntax { offset: 8 })
    );
    let valid = JsonPointer::new("/root/π~1", &limits).unwrap();
    assert_eq!(valid.tokens(), ["root", "π/"]);
}

#[test]
fn document_budget_bounds_both_authored_input_and_expanded_canonical_output() {
    let mut limits = Limits {
        max_document_bytes: 4,
        ..Limits::default()
    };
    let exhausted = JsonError::LimitExceeded {
        limit: LimitKind::DocumentBytes,
        maximum: 4,
    };
    assert_eq!(JsonDocument::new(b"null ", &limits).unwrap_err(), exhausted);
    assert_eq!(JsonDocument::new(b"1e-5", &limits).unwrap_err(), exhausted);
    limits.max_document_bytes = 7;
    assert_eq!(
        JsonDocument::new(b"1e-5", &limits).unwrap().as_bytes(),
        b"0.00001"
    );
}

#[test]
fn diagnostics_distinguish_representation_failures_and_expose_only_offsets_for_invalid_keys() {
    for (error, detail) in [
        (JsonError::UnsafeNumber, "number"),
        (JsonError::UnsupportedValue, "bytes"),
        (JsonError::NonCanonical, "canonical"),
        (JsonError::AllocationFailed, "allocation"),
        (JsonError::Serialization, "serialization"),
    ] {
        assert!(error.to_string().contains(detail));
    }
    let error = JsonDocument::new(br#"{"secret":0,"secret":1}"#, &Limits::default()).unwrap_err();
    let JsonError::DuplicateKey { offset } = error else {
        panic!("expected duplicate key")
    };
    let message = error.to_string();
    assert!(message.contains(&format!("byte {offset}")));
    assert!(!message.contains("secret"));
}

#[test]
fn unicode_preflight_round_trips_utf16_at_scalar_boundaries_without_consuming_the_delimiter() {
    let limits = Limits::default();
    for scalar in [
        '\0',
        '\u{7ff}',
        '\u{800}',
        '\u{d7ff}',
        '\u{e000}',
        '\u{ffff}',
        '\u{10000}',
        '😀',
        '\u{10ffff}',
    ] {
        let mut units = [0; 2];
        let spelling = scalar
            .encode_utf16(&mut units)
            .iter()
            .map(|unit| format!("{unit:04X}"))
            .collect::<Vec<_>>()
            .join("\\u");
        let input = format!("{spelling}\"");
        let mut parser = Parser {
            bytes: input.as_bytes(),
            pos: 0,
            budget: Accounting::new(&limits),
        };
        assert_eq!(parser.unicode_escape(), Ok(scalar));
        assert_eq!(parser.pos, spelling.len());
    }
}

#[test]
fn escaped_keys_and_values_share_scalar_identity_and_preserve_the_next_token() {
    let limits = Limits::default();
    let input = br#"{"\uD83D\uDE00":["\\\"\/\b\f\n\r\t","\u0000\u03c0\uD83d\ude00",true]}"#;
    let canonical = r#"{"😀":["\\\"/\b\f\n\r\t","\u0000π😀",true]}"#;
    let document = JsonDocument::new(input, &limits).unwrap();
    assert_eq!(document.as_bytes(), canonical.as_bytes());
    let duplicate = r#"{"😀":1,"\ud83d\ude00":2}"#;
    assert!(JsonDocument::new(duplicate.as_bytes(), &limits).is_err());
}

#[test]
fn malformed_escape_offsets_stop_at_the_first_invalid_byte_or_incomplete_pair() {
    for (input, offset) in [
        (r#""\"#, 2),
        (r#""\z""#, 2),
        ("\"π\n\"", 3),
        ("\"π\u{1f}\"", 3),
        (r#""\u1g00""#, 4),
        (r#""\ud800""#, 7),
        (r#""\udfff""#, 7),
        (r#""\ud800\u0041""#, 13),
        (r#""\ud800\uDC0""#, 12),
    ] {
        assert_eq!(
            JsonDocument::new(input.as_bytes(), &Limits::default()).unwrap_err(),
            JsonError::Syntax { offset },
            "{input}"
        );
    }
}
