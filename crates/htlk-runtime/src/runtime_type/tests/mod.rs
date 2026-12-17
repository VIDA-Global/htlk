use super::*;
use crate::{EvaluationFrame, Expression, ExpressionContext, ExpressionKind, ScalarLiteral};
use htlk_cbor::{FiniteFloat, Map};
mod projection;
mod protocol;

const POLICY: EvaluatorLimits = EvaluatorLimits {
    max_expression_depth: 64,
    max_value_bytes: 65536,
    max_collection_visits: 10000,
    max_regex_bytes: 256,
    max_regex_compiled_bytes: 65536,
    max_output_bytes: 65536,
    max_steps: 1000000,
};

#[test]
fn native_scalar_types_do_not_coerce_numbers_or_confuse_bytes_with_text() {
    let cases = [
        (P::Integer, Value::Integer(1)),
        (P::Float, Value::Float(FiniteFloat::new(1.0).unwrap())),
        (P::String, Value::Text("1".into())),
        (P::Bytes, Value::Bytes(vec![b'1'])),
        (P::Boolean, Value::Bool(true)),
        (P::Null, Value::Null),
    ];
    for (kind, value) in &cases {
        for (expected, _) in &cases {
            let result = validate_typed_value(
                value,
                &T::builtin(*expected),
                None,
                &Limits::default(),
                &POLICY,
            );
            assert_eq!(
                result.map(|_| ()),
                if kind == expected {
                    Ok(())
                } else {
                    Err(Error::OperandType)
                }
            );
        }
    }
    for expected in [P::Json, P::McpToolResult] {
        assert_eq!(
            validate_typed_value(
                &Value::Bytes(vec![1]),
                &T::builtin(expected),
                None,
                &Limits::default(),
                &POLICY
            )
            .unwrap_err(),
            Error::OperandType
        );
    }
}

#[test]
fn evaluated_record_keeps_float_and_null_in_the_native_representation() {
    let limits = Limits::default();
    let number = FiniteFloat::new(1.0).unwrap();
    let record = Expression::new(
        ExpressionKind::Record(vec![
            (
                "number".into(),
                Expression::literal(ScalarLiteral::Float(number)),
            ),
            ("missing".into(), Expression::literal(ScalarLiteral::Null)),
        ]),
        &limits,
    )
    .unwrap();
    let result = crate::evaluate(
        &record,
        ExpressionContext::Eval,
        &EvaluationFrame::default(),
        &limits,
        &POLICY,
    )
    .unwrap();
    let expected = Map::try_from_entries([
        ("missing".into(), Value::Null),
        ("number".into(), Value::Float(number)),
    ])
    .unwrap();
    assert_eq!(result.value, ResultValue::Present(Value::Map(expected)));
}

#[test]
fn regex_admission_requires_canonical_flags_and_exact_record_keys() {
    let limits = Limits::default();
    for flags in ["", "i", "im", "ims", "mi", "ii", "g"] {
        let doc = JsonDocument::new(
            format!(r#"{{"pattern":"abc","flags":"{flags}"}}"#).as_bytes(),
            &limits,
        )
        .unwrap();
        let result =
            validate_typed_value(doc.value(), &T::builtin(P::Regex), None, &limits, &POLICY);
        assert_eq!(result.is_ok(), matches!(flags, "" | "i" | "im" | "ims"));
    }
    let extra =
        JsonDocument::new(br#"{"pattern":"abc","flags":"i","extra":true}"#, &limits).unwrap();
    assert_eq!(
        validate_typed_value(extra.value(), &T::builtin(P::Regex), None, &limits, &POLICY)
            .unwrap_err(),
        Error::OperandType
    );
}
