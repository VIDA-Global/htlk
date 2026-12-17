use super::*;
mod tools;

fn document(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

#[test]
fn published_errors_require_both_text_fields_and_room_for_the_expanded_record() {
    let limits = Limits::default();
    let ty = T::builtin(P::Error);
    let valid = document(r#"{"code":"E_SAMPLE","message":"redacted"}"#);
    validate_typed_value(valid.value(), &ty, None, &limits, &POLICY).unwrap();
    for raw in [
        r#"{"code":"E_SAMPLE"}"#,
        r#"{"message":"redacted"}"#,
        r#"{"code":1,"message":"redacted"}"#,
    ] {
        assert_eq!(
            validate_typed_value(document(raw).value(), &ty, None, &limits, &POLICY).unwrap_err(),
            Error::OperandType
        );
    }
    let nested = |remaining| {
        let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
        matches_type(
            valid.value(),
            &ty,
            None,
            &mut meter,
            limits.max_depth - remaining,
        )
    };
    assert_eq!(nested(2), Ok(true));
    assert_eq!(nested(1), Err(Error::Limit("value validation depth")));
}

#[test]
fn resource_projection_requires_a_native_snapshot_and_preserves_the_requested_uri() {
    let limits = &Limits::default();
    let server = crate::digest::hash_bytes(b"server");
    let descriptor = crate::digest::hash_bytes(b"descriptor");
    let raw = format!(
        r#"{{"server_identity":"{server}","descriptor_digest":"{descriptor}","requested_uri":"file:///a%2Fb","contents":[{{"kind":"text","uri":"file:///part","text":"ok"}}]}}"#
    );
    let read = |value: &Value| {
        project_typed_value(
            value,
            &T::builtin(P::McpResourceResult),
            &[PathStep::Field("requested_uri".into())],
            None,
            limits,
            &POLICY,
        )
        .map(|r| r.value)
    };
    assert_eq!(
        read(document(&raw).value()),
        Ok(ResultValue::Present(Value::Text("file:///a%2Fb".into())))
    );
    for changed in [
        raw.replace(&descriptor.to_string(), "invalid"),
        raw.replace(r#""kind":"text""#, r#""kind":"bytes""#),
        raw.replace(r#""text":"ok""#, r#""text":false"#),
    ] {
        assert_eq!(read(document(&changed).value()), Err(Error::OperandType));
    }
}

#[test]
fn prompt_messages_require_valid_roles_and_blocks_but_invalid_prompts_can_still_be_json() {
    let limits = &Limits::default();
    let prompt = T::builtin(P::McpPromptResult);
    let either = T::new(
        K::Union(vec![prompt.clone(), T::builtin(P::Json)]),
        TypeContext::Value,
        limits,
    )
    .unwrap();
    let valid = r#"{"messages":[{"role":"user","content":{"type":"text","text":"ok"}}]}"#;
    let valid = document(valid);
    let path = [
        PathStep::Field("messages".into()),
        PathStep::Index(0),
        PathStep::Field("role".into()),
    ];
    let role = project_typed_value(valid.value(), &prompt, &path, None, limits, &POLICY).unwrap();
    assert_eq!(role.value, ResultValue::Present(Value::Text("user".into())));
    for raw in [
        r#"{"messages":[{"role":"system","content":{"type":"text","text":"bad"}}]}"#,
        r#"{"messages":[{"role":"user","content":{"type":"text","text":false}}]}"#,
        r#"{"messages":[{"role":"user","content":{"type":"image","mimeType":"image/png","data":"!"}}]}"#,
    ] {
        let value = document(raw);
        let mut meter = EvaluationMeter::new(&POLICY, limits).unwrap();
        assert_eq!(
            matches_type(value.value(), &prompt, None, &mut meter, 1),
            Ok(false)
        );
        assert_eq!(
            validate_typed_value(value.value(), &prompt, None, limits, &POLICY).unwrap_err(),
            Error::OperandType
        );
        validate_typed_value(value.value(), &either, None, limits, &POLICY).unwrap();
    }
}
