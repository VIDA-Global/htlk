//! Public wire and value ingress must agree on nested failures without exposing input.
use super::*;
use crate::JsonDocument;
use std::error::Error;

fn rejected(inner: &str, context: TypeContext) -> TypeError {
    let limits = Limits::default();
    let json = format!(r#"["map",["list",{inner}]]"#);
    let doc = JsonDocument::new(json.as_bytes(), &limits).unwrap();
    let bytes = htlk_cbor::encode(doc.value(), &limits).unwrap();
    let error = ValueType::decode(&bytes, context, &limits).unwrap_err();
    assert_eq!(
        ValueType::from_value(doc.value(), context, &limits).unwrap_err(),
        error
    );
    assert!(!error.to_string().contains("private"));
    error
}

#[test]
fn nested_wire_errors_preserve_the_failed_constraint_across_both_ingress_forms() {
    use TypeError::*;
    for (inner, expected, guidance) in [
        (r#""private""#, UnknownBuiltin, "built-in"),
        (r#"["private",null]"#, UnknownConstructor, "constructor"),
        (r#"["union",["null"]]"#, UnionCardinality, "two distinct"),
        (
            r#"["union",["null",["union",["string","integer"]]]]"#,
            NonCanonical("nested union"),
            "flattened",
        ),
        (
            r#"["union",["string","string"]]"#,
            NonCanonical("union encoded-byte ordering/uniqueness"),
            "encoded bytes",
        ),
        (
            r#"["enum",["z","private"]]"#,
            NonCanonical("enum UTF-8 ordering"),
            "UTF-8",
        ),
        (r#"["enum",[]]"#, EmptyEnum, "at least one"),
        (
            r#"["enum",["private","private"]]"#,
            DuplicateEnumMember,
            "duplicate",
        ),
        (r#"["enum",[false]]"#, InvalidShape("enum member"), "string"),
        (
            r#"["list"]"#,
            InvalidShape("constructor arity"),
            "arguments",
        ),
        (r#"["var","private"]"#, SignatureOnly("var"), "variables"),
        (
            r#"["function",[],{}]"#,
            SignatureOnly("function"),
            "Function types",
        ),
    ] {
        let error = rejected(inner, TypeContext::Value);
        assert_eq!(error, expected);
        assert!(error.to_string().contains(guidance), "{error}");
        assert!(error.source().is_none());
    }
}

#[test]
fn record_ports_report_missing_metadata_separately_from_malformed_values() {
    use TypeError::*;
    for (port, expected, guidance) in [
        (
            r#"{"type":"string"}"#,
            MissingPortField("required"),
            "required field",
        ),
        (
            r#"{"required":false}"#,
            MissingPortField("type"),
            "type field",
        ),
        (
            r#"{"type":"integer","required":1}"#,
            InvalidShape("required boolean"),
            "boolean",
        ),
        (
            r#"{"type":"integer","required":true,"private":1}"#,
            UnknownPortField,
            "only type and required",
        ),
    ] {
        let inner = format!(r#"["record",{{"private":{port}}}]"#);
        let error = rejected(&inner, TypeContext::Value);
        assert_eq!(error, expected);
        assert!(error.to_string().contains(guidance), "{error}");
    }
}

#[test]
fn wrapped_schema_and_signature_failures_keep_the_underlying_cause_redacted() {
    for inner in [r#"["schema","private"]"#, r#"["var","private-key"]"#] {
        let error = rejected(inner, TypeContext::Signature);
        let source = error.source().unwrap();
        assert!(!source.to_string().contains("private"));
        assert!(error.to_string().contains(&source.to_string()));
        match error {
            TypeError::Digest(_) => assert!(error.to_string().contains("digest")),
            TypeError::Identifier(_) => assert!(error.to_string().contains("identifier")),
            _ => panic!("expected a wrapped representation error"),
        }
    }
}
