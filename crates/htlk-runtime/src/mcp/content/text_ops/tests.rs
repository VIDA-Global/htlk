use super::*;
use crate::EvaluatorLimits;

const POLICY: EvaluatorLimits = EvaluatorLimits {
    max_expression_depth: 8,
    max_value_bytes: 1024,
    max_collection_visits: 3,
    max_regex_bytes: 128,
    max_regex_compiled_bytes: 65536,
    max_output_bytes: 1024,
    max_steps: 100000,
};

fn select(input: &str, index: Value) -> Result<V, E> {
    let regex = Map::try_from_entries([
        ("pattern".into(), Value::Text("^item:([a-z]+)(!)?$".into())),
        ("flags".into(), Value::Text("im".into())),
    ])
    .unwrap();
    let arguments = [Value::Text(input.into()), Value::Map(regex), index]
        .map(|value| A::Value(V::Present(value)));
    let (pattern, flags, group) = capture_args(&arguments)?;
    let mut meter = EvaluationMeter::new(&POLICY, &Limits::default())?;
    let compiled = crate::evaluate::compile_regex_for_match(pattern, flags, &mut meter)?;
    capture(input, compiled, group, &mut meter)
}

#[test]
fn capture_preserves_case_and_distinguishes_missing_groups_from_ambiguous_matches() {
    let input = "skip\nITEM:AbC\nskip";
    for (group, expected) in [(0, "ITEM:AbC"), (1, "AbC")] {
        assert_eq!(
            select(input, Value::Integer(group)),
            Ok(V::Present(Value::Text(expected.into())))
        );
    }
    assert_eq!(select(input, Value::Integer(2)), Ok(V::Absent));
    assert_eq!(select("no match", Value::Integer(1)), Ok(V::Absent));
    assert_eq!(
        select("item:a\nitem:b!", Value::Integer(2)),
        Err(E::OperandType)
    );
    assert_eq!(select(input, Value::Null), Err(E::OperandType));
    for group in [-1, 3] {
        assert_eq!(
            select(input, Value::Integer(group)),
            Err(E::InvalidProjection)
        );
    }
}

#[test]
fn joined_text_budget_includes_the_canonical_cbor_length_header() {
    for size in [0, 23, 24, 255, 256, 65535, 65536] {
        let mut limits = Limits::default();
        let value = Value::Text("x".repeat(size));
        limits.max_document_bytes = htlk_executable::cbor::encode(&value, &limits)
            .unwrap()
            .len();
        check_size(size, &limits).unwrap();
        limits.max_document_bytes -= 1;
        assert_eq!(check_size(size, &limits), Err(E::Limit("joined text")));
    }
    let values = ["é", "", "中"].map(|text| Value::Text(text.into()));
    let mut meter = EvaluationMeter::new(&POLICY, &Limits::default()).unwrap();
    assert_eq!(join(&values, "🦀", &mut meter).unwrap(), "é🦀🦀中");
    assert!(matches!(
        join(&values[..1], "", &mut meter),
        Err(E::Limit(_))
    ));
}
