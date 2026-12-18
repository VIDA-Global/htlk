use super::*;

#[test]
fn nested_graph_diagnostics_preserve_duplicate_and_domain_specific_codes() {
    use GraphRecordError as Graph;
    let duplicate = Map::try_from_entries([
        ("key".to_owned(), Value::Null),
        ("key".to_owned(), Value::Integer(1)),
    ])
    .unwrap_err();
    let malformed = cbor::decode(&[], &Limits::default()).unwrap_err();
    for (error, expected) in [
        (Graph::Codec(duplicate.clone()), "C_DUPLICATE"),
        (Graph::Codec(malformed.clone()), "C_SCOPE"),
        (
            Graph::Type(TypeError::Codec(duplicate.clone())),
            "C_DUPLICATE",
        ),
        (Graph::Type(TypeError::Codec(malformed.clone())), "C_TYPE"),
        (Graph::Type(TypeError::DuplicateEnumMember), "C_DUPLICATE"),
        (
            Graph::Expression(ExpressionError::Codec(duplicate)),
            "C_DUPLICATE",
        ),
        (
            Graph::Expression(ExpressionError::Codec(malformed)),
            "C_TYPE",
        ),
        (
            Graph::Expression(ExpressionError::DuplicateField),
            "C_DUPLICATE",
        ),
        (
            Graph::Expression(ExpressionError::InvalidRegexFlags),
            "C_REGEX",
        ),
        (
            Graph::Expression(ExpressionError::TemplateParameterMismatch),
            "C_PROMPT",
        ),
        (Graph::DuplicateId("edge"), "C_DUPLICATE"),
        (Graph::InvalidBound("max_iterations"), "C_LOOP"),
        (
            Graph::Options(ExecutionOptionsError::ZeroNotAllowed("timeout_ms")),
            "C_POLICY",
        ),
    ] {
        let failure = graph_error(error);
        assert_eq!(failure.diagnostics.len(), 1);
        assert_eq!(failure.diagnostics[0].code, expected);
    }
}
