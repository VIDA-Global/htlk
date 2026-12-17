use super::*;
use htlk_analyzer::{NativeSchemaOptions, SchemaCatalog, embedded_schema_base};

#[test]
fn mixed_container_alternatives_do_not_grant_each_other_path_steps() {
    let limits = Limits::default();
    let ty = |kind| T::new(kind, TypeContext::Value, &limits).unwrap();
    let int = T::builtin(P::Integer);
    let record = ty(K::Record(vec![("0".into(), Port::new(int.clone(), false))]));
    let list = ty(K::List(Box::new(int)));
    let union = ty(K::Union(vec![record, list, T::builtin(P::String)]));
    let project = |value: &Value, step| {
        project_typed_value(value, &union, &[step], None, &limits, &POLICY).map(|r| r.value)
    };
    let field = || PathStep::Field("0".into());
    let index = || PathStep::Index(0);
    let object = Value::Map(Map::try_from_entries([("0".into(), Value::Integer(1))]).unwrap());
    let array = Value::Array(vec![Value::Integer(2)]);
    assert_eq!(
        project(&object, field()),
        Ok(ResultValue::Present(Value::Integer(1)))
    );
    assert_eq!(
        project(&array, index()),
        Ok(ResultValue::Present(Value::Integer(2)))
    );
    assert_eq!(
        project(&Value::Map(Map::new()), field()),
        Ok(ResultValue::Absent)
    );
    assert_eq!(project(&object, index()), Err(Error::InvalidProjection));
    assert_eq!(project(&array, field()), Err(Error::InvalidProjection));
    assert_eq!(
        project(&Value::Text("0".into()), index()),
        Err(Error::InvalidProjection)
    );
}

fn schemas(raw: &str) -> (NativeSchemas, crate::digest::Digest) {
    let limits = Limits::default();
    let document = JsonDocument::new(raw.as_bytes(), &limits).unwrap();
    let digest = document.digest();
    let uri = embedded_schema_base(&document, &limits).unwrap();
    let catalog = SchemaCatalog::new(vec![(uri, document)], &limits).unwrap();
    (
        NativeSchemas::compile(&catalog, NativeSchemaOptions::default(), &limits).unwrap(),
        digest,
    )
}

#[test]
fn escaped_instance_locations_preserve_optional_field_authority_across_arrays() {
    let (schemas, id) = schemas(
        r#"{"type":"object","properties":{"~/":{"type":"array","items":{"type":"object","properties":{"leaf":{"type":"integer"}}}}}}"#,
    );
    let limits = Limits::default();
    let value = JsonDocument::new(br#"{"~/":[{},{"leaf":1}]}"#, &limits).unwrap();
    let project = |index, name: &str| {
        let path = [
            PathStep::Field("~/".into()),
            PathStep::Index(index),
            PathStep::Field(name.into()),
        ];
        schema::SchemaProjection::new(&schemas, id, &path, &limits)?
            .evaluate(value.value(), &POLICY)
            .map(|r| r.value)
    };
    assert_eq!(project(0, "leaf"), Ok(ResultValue::Absent));
    assert_eq!(
        project(1, "leaf"),
        Ok(ResultValue::Present(Value::Integer(1)))
    );
    assert_eq!(project(0, "other"), Err(Error::InvalidProjection));
    assert_eq!(project(2, "leaf"), Err(Error::InvalidProjection));
}

#[test]
fn projection_distinguishes_instance_pointer_and_annotation_output_limits() {
    let (schemas, id) = schemas(r#"{"type":"object","properties":{"leaf":{"type":"integer"}}}"#);
    let limits = Limits {
        max_document_bytes: 128,
        ..Default::default()
    };
    let token = "/".repeat(65);
    let root = Value::Map(Map::try_from_entries([(token.clone(), Value::Null)]).unwrap());
    let project = |field: &str, policy: &EvaluatorLimits| {
        let path = [PathStep::Field(field.into())];
        schema::SchemaProjection::new(&schemas, id, &path, &limits)?
            .evaluate(&root, policy)
            .map(|r| r.value)
    };
    assert_eq!(
        project(&token, &POLICY),
        Err(Error::Limit("schema projection path"))
    );
    assert_eq!(
        project("leaf", &POLICY),
        Err(Error::Limit("schema projection evaluation"))
    );
    let small = EvaluatorLimits {
        max_value_bytes: 32,
        ..POLICY
    };
    assert!(matches!(
        project("leaf", &small),
        Err(Error::Codec(error)) if matches!(error.kind(), htlk_cbor::ErrorKind::LimitExceeded {
            limit: htlk_cbor::LimitKind::DocumentBytes, maximum: 32
        })
    ));
}
