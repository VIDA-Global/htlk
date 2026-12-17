//! Conservative inference must not replace validation against the original resource.
use super::*;
mod locations;
mod projections;
mod samples;
use htlk_executable::{
    BuiltinType, JsonDocument, PathStep, ValueType, ValueTypeKind, cbor::Limits, digest::Digest,
};

fn catalog(text: &str) -> (SchemaCatalog, Digest) {
    let limits = Limits::default();
    let doc = JsonDocument::new(text.as_bytes(), &limits).unwrap();
    let uri = embedded_schema_base(&doc, &limits).unwrap();
    let digest = doc.digest();
    (
        SchemaCatalog::new(vec![(uri, doc)], &limits).unwrap(),
        digest,
    )
}

fn compile(text: &str) -> (NativeSchemas, Digest) {
    let (catalog, id) = catalog(text);
    let schemas =
        NativeSchemas::compile(&catalog, NativeSchemaOptions::default(), &Limits::default())
            .unwrap();
    (schemas, id)
}

#[test]
fn tuple_prefix_and_tail_are_zero_based_and_do_not_imply_array_length() {
    let limits = Limits::default();
    let (schemas, id) =
        compile(r#"{"type":"array","prefixItems":[{"type":"boolean"}],"items":{"type":"string"}}"#);
    let (root, _) = schemas.projection_hint(&id, &[], &limits).unwrap();
    let ValueTypeKind::List(item) = root.value_type().kind() else {
        panic!("array family")
    };
    assert_eq!(**item, ValueType::builtin(BuiltinType::Json));
    for (index, family) in [
        (0, BuiltinType::Boolean),
        (1, BuiltinType::String),
        (u64::MAX, BuiltinType::String),
    ] {
        let (hint, _) = schemas
            .projection_hint(&id, &[PathStep::Index(index)], &limits)
            .unwrap();
        assert_eq!(*hint.value_type(), ValueType::builtin(family));
    }
    for (instance, valid) in [
        ("[]", true),
        (r#"[false,"text"]"#, true),
        ("[false,true]", false),
        ("[0]", false),
    ] {
        let json = JsonDocument::new(instance.as_bytes(), &limits).unwrap();
        assert_eq!(
            schemas
                .validate_schema_value(&id, json.value(), &limits)
                .unwrap(),
            valid
        );
        assert_eq!(
            schemas
                .validate_schema_document(&id, &json, &limits)
                .unwrap(),
            valid
        );
    }
}

#[test]
fn open_shapes_and_recursion_preserve_uncertainty() {
    let limits = Limits::default();
    for (text, step) in [
        (r#"{"type":"array"}"#, PathStep::Index(1)),
        (
            r#"{"type":"array","items":true}"#,
            PathStep::Field("x".into()),
        ),
        (r#"{"type":"object","properties":{}}"#, PathStep::Index(0)),
        (
            r#"{"type":"object","properties":{}}"#,
            PathStep::Field("x".into()),
        ),
        (
            r#"{"type":"object","patternProperties":{"^x":{"type":"boolean"}},"additionalProperties":false}"#,
            PathStep::Field("x".into()),
        ),
    ] {
        let (schemas, id) = compile(text);
        let (port, _) = schemas.projection_hint(&id, &[step], &limits).unwrap();
        assert_eq!(*port.value_type(), ValueType::builtin(BuiltinType::Json));
    }
    let (catalog, _) = catalog(r##"{"$id":"https://example.org/recursive","$ref":"#"}"##);
    let uri = "https://example.org/recursive";
    for depth in [0, 1, 12] {
        let bounded = Limits {
            max_depth: depth,
            ..limits
        };
        let (port, _) = hints::projection_hint(&catalog, uri, &[], &bounded).unwrap();
        assert_eq!(*port.value_type(), ValueType::builtin(BuiltinType::Json));
    }
}

#[test]
fn invalid_instances_and_unregistered_digests_cannot_emit_projection_authority() {
    let limits = Limits::default();
    let (schemas, id) = compile(
        r#"{"type":"object","dependentSchemas":{"a":{"required":["b"],"properties":{"b":{"type":"boolean"}}}}}"#,
    );
    let invalid = JsonDocument::new(br#"{"a":1}"#, &limits).unwrap();
    let valid = JsonDocument::new(br#"{"a":1,"b":true}"#, &limits).unwrap();
    let mut buffer = Vec::new();
    assert_eq!(
        schemas.projection_evaluation(&id, &invalid, &mut buffer, &limits),
        Err(NativeSchemaError::EngineFailure)
    );
    assert!(buffer.is_empty());
    assert_eq!(
        schemas.validate_schema_value(&valid.digest(), valid.value(), &limits),
        Err(NativeSchemaError::UnknownRoot)
    );
    schemas
        .projection_evaluation(&id, &valid, &mut buffer, &limits)
        .unwrap();
    let annotations: serde_json::Value = serde_json::from_slice(&buffer).unwrap();
    assert_eq!(annotations["valid"], true);
    assert_eq!(
        schemas.projection_evaluation(&id, &valid, &mut &mut [0u8; 1][..], &limits),
        Err(NativeSchemaError::EngineFailure)
    );
}

#[test]
fn native_options_and_vocabulary_declarations_fail_before_validation() {
    let limits = Limits::default();
    let (empty, _) = catalog("{}");
    for options in [
        NativeSchemaOptions {
            max_pattern_bytes: 0,
            ..Default::default()
        },
        NativeSchemaOptions {
            max_regex_compiled_bytes: 0,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            NativeSchemas::compile(&empty, options, &limits),
            Err(NativeSchemaError::InvalidOptions)
        ));
    }
    for value in [r#"{"relative":true}"#, r#"{"urn:example":"yes"}"#, "[]"] {
        let (invalid, _) = catalog(&format!(r#"{{"$vocabulary":{value}}}"#));
        assert!(matches!(
            NativeSchemas::compile(&invalid, NativeSchemaOptions::default(), &limits),
            Err(NativeSchemaError::InvalidSchema)
        ));
    }
    compile(
        r#"{"$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"urn:unknown":false}}"#,
    );
}
