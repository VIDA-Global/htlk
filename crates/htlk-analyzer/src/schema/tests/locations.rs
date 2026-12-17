use super::*;
use htlk_executable::cbor::LimitKind;

#[test]
fn retained_index_counts_each_escaped_ancestor_and_empty_token_in_utf8_bytes() {
    let mut limits = Limits::default();
    let document = JsonDocument::new(
        r#"{"properties":{"π/~":{"properties":{"":{"items":true}}}}}"#.as_bytes(),
        &limits,
    )
    .unwrap();
    let paths = [
        "",
        "/properties/π~1~0",
        "/properties/π~1~0/properties/",
        "/properties/π~1~0/properties//items",
    ];
    let exact: usize = paths
        .iter()
        .map(|p| 1 + p.matches('/').count() + p.len())
        .sum();
    limits.max_document_bytes = exact;
    let index = SchemaLocations::new(&document, &limits).unwrap();
    assert_eq!(index.document_digest(), document.digest());
    assert_eq!(
        index
            .pointers()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        paths
    );
    limits.max_document_bytes -= 1;
    JsonDocument::decode(document.as_bytes(), &limits).unwrap();
    assert!(
        matches!(SchemaLocations::new(&document,&limits),Err(SchemaLocationError::LimitExceeded{limit:LimitKind::DocumentBytes,maximum}) if maximum==exact-1)
    );
}

#[test]
fn nested_dialects_apply_only_at_schema_locations() {
    let limits = Limits::default();
    let index = |dialect: &str| {
        let text =
            format!(r#"{{"examples":[{{"$schema":"ignored"}}],"items":{{"$schema":{dialect}}}}}"#);
        SchemaLocations::new(
            &JsonDocument::new(text.as_bytes(), &limits).unwrap(),
            &limits,
        )
    };
    for fragment in ["", "#"] {
        let accepted = index(&format!("\"{JSON_SCHEMA_DIALECT}{fragment}\"")).unwrap();
        assert_eq!(accepted.pointers().len(), 2);
    }
    assert!(matches!(
        index("true"),
        Err(SchemaLocationError::InvalidKeyword("$schema"))
    ));
    assert!(matches!(
        index("\"urn:other\""),
        Err(SchemaLocationError::UnsupportedDialect)
    ));
}

#[test]
fn required_unknown_vocabulary_reports_the_original_subschema_not_a_rewritten_uri() {
    let (catalog, digest) =
        catalog(r#"{"$defs":{"a/~":{"$id":"urn:child","$vocabulary":{"urn:unknown":true}}}}"#);
    let diagnostic =
        NativeSchemas::compile_diagnostic(&catalog, Default::default(), &Limits::default())
            .err()
            .unwrap();
    assert_eq!(diagnostic.error, NativeSchemaError::UnsupportedVocabulary);
    let location = diagnostic.location.unwrap();
    assert_eq!(location.document, digest);
    assert_eq!(location.pointer.to_string(), "/$defs/a~1~0");
}

#[test]
fn a_reference_to_an_embedded_resource_uses_its_declared_base() {
    let (schemas, id) = compile(
        r#"{"$defs":{"entry":{"$id":"https://example.org/entry","type":"boolean"}},"$ref":"https://example.org/entry"}"#,
    );
    let limits = Limits::default();
    for (raw, valid) in [("false", true), ("0", false)] {
        let value = JsonDocument::new(raw.as_bytes(), &limits).unwrap();
        assert_eq!(
            schemas
                .validate_schema_document(&id, &value, &limits)
                .unwrap(),
            valid
        );
    }
}
