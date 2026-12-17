use super::*;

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
