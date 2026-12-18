//! Schema resources, native validation and conservative inference.
mod catalog;
mod hints;
mod inference;
mod locations;
mod native;
mod projection;
mod resources;
#[cfg(test)]
mod tests;
pub use catalog::{
    ResolvedSchema, SchemaCatalog, SchemaClosure, SchemaReference, SchemaReferenceKind,
};
pub use inference::{
    InferenceContext, InferenceError, InferenceLimits, InferencePolicy, InferenceRevision,
    InferenceSample, InferenceSampleKind, SCHEMA_INFERENCE_PROFILE, SampleObservation,
    infer_schema,
};
pub use locations::{JSON_SCHEMA_DIALECT, SchemaLocationError, SchemaLocations};
pub use native::{
    NativeSchemaDiagnostic, NativeSchemaError, NativeSchemaOptions, NativeSchemas,
    SchemaDiagnosticLocation,
};
pub use projection::DECLARED_FIELDS;
pub use resources::{SchemaResourceError, SchemaResources, embedded_schema_base};

#[test]
fn nested_resource_anchors_resolve_only_at_schema_locations() {
    use htlk_executable::{JsonDocument, JsonPointer, cbor::Limits};
    let limits = Limits::default();
    let document = JsonDocument::new(
        br#"{"$defs":{"a/b":{"$id":"child","$anchor":"ok","examples":[{"$anchor":"ignored"}]}}}"#,
        &limits,
    )
    .unwrap();
    let index = SchemaLocations::new(&document, &limits).unwrap();
    let resources = SchemaResources::new(&document, "https://example.org/root", &limits).unwrap();
    let root = JsonPointer::new("", &limits).unwrap();
    let child = JsonPointer::new("/$defs/a~1b", &limits).unwrap();
    assert_eq!(index.pointers(), &[root.clone(), child.clone()]);
    assert_eq!(index.document_digest(), resources.document_digest());
    assert_eq!(
        resources.resolve(&root, "child#ok", &limits).unwrap(),
        &child
    );
    assert_eq!(resources.resolve(&child, "#ok", &limits).unwrap(), &child);
    assert!(resources.resolve(&root, "#ok", &limits).is_err());
    assert!(resources.resolve(&child, "#ignored", &limits).is_err());
}
