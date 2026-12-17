use super::*;
use htlk_executable::cbor::LimitKind;

#[test]
fn schema_resource_paths_remove_only_literal_dot_segments_and_keep_empty_segments() {
    let limits = Limits::default();
    let doc = JsonDocument::new(
        br#"{"$defs":{"a":{"$id":"../a//%2e/"},"b":{"$id":"urn:."}}}"#,
        &limits,
    )
    .unwrap();
    let resources = SchemaResources::new(&doc, "https://example.org/base/root", &limits).unwrap();
    let root = htlk_executable::JsonPointer::new("", &limits).unwrap();
    for (reference, name) in [
        ("../a//%2e/.", "a"),
        ("/a//%2e/child/..", "a"),
        ("../.././a//%2e/", "a"),
        ("urn:", "b"),
        ("urn:..", "b"),
        ("urn:.././.", "b"),
    ] {
        let target = resources.resolve(&root, reference, &limits).unwrap();
        assert_eq!(target.to_string(), format!("/$defs/{name}"), "{reference}");
    }
}

#[test]
fn opaque_child_resources_resolve_local_dynamic_anchors_without_inheriting_the_parent_base() {
    let limits = Limits::default();
    let doc = JsonDocument::new(
        br#"{"$anchor":"item","$defs":{"child":{"$id":"urn:child","$anchor":"item","$dynamicAnchor":"item"}}}"#,
        &limits,
    ).unwrap();
    let parent = "https://example.org/root";
    let resources = SchemaResources::new(&doc, parent, &limits).unwrap();
    let root = htlk_executable::JsonPointer::new("", &limits).unwrap();
    let child = resources.resolve(&root, "urn:child#item", &limits).unwrap();
    assert_eq!(child.to_string(), "/$defs/child");
    assert!(resources.is_dynamic_anchor("urn:child", "item"));
    assert!(!resources.is_dynamic_anchor(parent, "item"));
    assert_eq!(resources.resolve(child, "#item", &limits).unwrap(), child);
    assert_eq!(
        resources
            .resolve(child, "https://example.org/root#item", &limits)
            .unwrap(),
        &root
    );
    for relative in ["next", "../next", "?revision=2"] {
        assert_eq!(
            resources.resolve(child, relative, &limits),
            Err(SchemaResourceError::NonHierarchicalBase)
        );
    }
}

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
