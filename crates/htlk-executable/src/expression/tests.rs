use super::*;
use crate::cbor::LimitKind;

#[test]
fn byte_literals_preserve_nul_and_non_utf8_octets_on_the_wire() {
    let limits = Limits::default();
    let literal = Expression::literal(ScalarLiteral::Bytes(vec![0, 0xff, 0x80]));
    let encoded = literal.encode(&limits).unwrap();
    assert_eq!(Expression::decode(&encoded, &limits).unwrap(), literal);
}

#[test]
fn expression_diagnostics_explain_reference_scope_and_preserve_conversion_causes() {
    use ExpressionError as Error;
    use std::error::Error as _;
    for (error, detail) in [
        (Error::UnknownConstructor, "constructor"),
        (Error::InvalidRegexFlags, "at most once"),
        (Error::DuplicateField, "unique names"),
        (Error::InvalidTemplateParameter, "boolean"),
        (Error::UnknownFunction, "function"),
        (Error::InvalidIndex, "9223372036854775807"),
        (Error::TemplateParameterMismatch, "substitution"),
        (Error::NonCanonical("regex flag order"), "i, m, s"),
        (Error::NonCanonical("nested get"), "single projection"),
        (Error::NonCanonical("get on reference"), "reference's path"),
        (Error::NonCanonical("record field UTF-8 order"), "UTF-8"),
        (Error::NonCanonical("template literal segments"), "adjacent"),
        (Error::ForbiddenReference("input"), "Input"),
        (Error::ForbiddenReference("output"), "Node output"),
        (Error::ForbiddenReference("scope_output"), "Proposed output"),
        (Error::ForbiddenReference("carried"), "Loop-carried"),
        (Error::ForbiddenReference("next"), "next-value"),
        (Error::ForbiddenReference("node outcome"), "Node outcome"),
    ] {
        assert!(error.to_string().contains(detail));
    }
    for error in [
        Error::ForbiddenReference("secret"),
        Error::NonCanonical("secret"),
    ] {
        assert!(!error.to_string().contains("secret"));
    }
    let digest = "secret".parse::<Digest>().unwrap_err();
    for error in [
        Error::Digest(digest),
        Error::Type(crate::TypeError::UnknownBuiltin),
    ] {
        let cause = error.source().unwrap();
        assert!(error.to_string().contains(&cause.to_string()));
        assert!(!error.to_string().contains("secret"));
    }
}

#[test]
fn record_and_render_preflight_match_the_depth_of_the_encoded_tree() {
    let limits = Limits::default();
    let leaf = Expression::literal(ScalarLiteral::Boolean(false));
    let record =
        Expression::new(ExpressionKind::Record(vec![("π".into(), leaf)]), &limits).unwrap();
    let render = Expression::new(
        ExpressionKind::Render {
            template: Digest::from_bytes([7; 32]),
            arguments: vec![("input".parse().unwrap(), record.clone())],
        },
        &limits,
    )
    .unwrap();
    let nested = Expression::new(ExpressionKind::List(vec![render.clone()]), &limits).unwrap();
    for (expression, depth) in [(record, 4), (render, 6), (nested, 8)] {
        let exact = Limits {
            max_depth: depth,
            ..Limits::default()
        };
        let short = Limits {
            max_depth: depth - 1,
            ..Limits::default()
        };
        let value = expression.to_value(&exact).unwrap();
        assert!(htlk_cbor::encode(&value, &short).is_err());
        assert!(matches!(
            expression.to_value(&short),
            Err(ExpressionError::LimitExceeded {
                limit: LimitKind::Depth,
                ..
            })
        ));
        let bytes = htlk_cbor::encode(&value, &exact).unwrap();
        assert_eq!(Expression::decode(&bytes, &exact).unwrap(), expression);
    }
}

#[test]
fn carried_presence_has_a_distinct_wire_identity_and_unknown_operators_are_rejected() {
    let text = |s: &str| Value::Text(s.into());
    let reference = Value::Array(vec![
        text("ref"),
        Value::Array(vec![text("carried"), text("item")]),
        Value::Array(vec![]),
    ]);
    let call = Value::Array(vec![
        text("call"),
        Value::Array(vec![text("core"), text("present")]),
        Value::Array(vec![reference.clone()]),
    ]);
    let limits = Limits::default();
    let expression = Expression::from_value(&call, &limits).unwrap();
    let ExpressionKind::Call {
        function: FunctionId::Core(CoreFunction::Present),
        arguments,
    } = expression.kind()
    else {
        panic!()
    };
    assert!(
        matches!(arguments[0].kind(),ExpressionKind::Ref{source:ValueReference::Carried(name),path} if name.as_str()=="item" && path.is_empty())
    );
    assert_eq!(expression.to_value(&limits).unwrap(), call);
    let unknown = Value::Array(vec![text("unknown"), reference.clone(), reference]);
    assert!(matches!(
        Expression::from_value(&unknown, &limits),
        Err(ExpressionError::UnknownConstructor)
    ));
}
