use super::*;
use htlk_analyzer::{NativeSchemaOptions, SchemaCatalog, embedded_schema_base};

#[test]
fn schema_path_limits_cover_utf8_fields_signed_indices_and_each_step() {
    let (schemas, id) = schemas("{}");
    let admit = |path: &[PathStep], bytes| {
        let limits = Limits {
            max_depth: 2,
            max_document_bytes: bytes,
        };
        schema::SchemaProjection::new(&schemas, id, path, &limits).map(|projection| {
            assert_eq!(projection.schema(), id);
            assert_eq!(projection.path(), path);
        })
    };
    let overflow = Err(Error::Limit("schema projection path"));
    let path = [
        PathStep::Field("π".into()),
        PathStep::Index(i64::MAX as u64),
    ];
    assert_eq!(admit(&path, 28), Ok(()));
    assert_eq!(admit(&path, 27), overflow);
    assert_eq!(admit(&[], 0), Ok(()));
    assert_eq!(admit(&vec![PathStep::Index(0); 3], 100), overflow);
    assert_eq!(
        admit(&[PathStep::Index(1 << 63)], 100),
        Err(Error::InvalidProjection)
    );
}

#[test]
fn a_present_field_wins_over_an_alternative_that_does_not_declare_it() {
    let limits = Limits::default();
    let ty = |kind| T::new(kind, TypeContext::Value, &limits).unwrap();
    let variant = |name: &str| {
        ty(K::Record(vec![(
            name.into(),
            Port::new(T::builtin(P::Integer), true),
        )]))
    };
    let union = ty(K::Union(vec![variant("left"), variant("right")]));
    let value = JsonDocument::new(br#"{"left":1,"right":2}"#, &limits).unwrap();
    for (key, expected) in [("left", 1), ("right", 2)] {
        let path = [PathStep::Field(key.into())];
        let result =
            project_typed_value(value.value(), &union, &path, None, &limits, &POLICY).unwrap();
        assert_eq!(result.value, ResultValue::Present(Value::Integer(expected)));
    }
}

#[test]
fn rejected_outer_record_cannot_grant_a_deep_field_even_when_the_inner_value_matches() {
    let limits = Limits::default();
    let ty = |kind| T::new(kind, TypeContext::Value, &limits).unwrap();
    let field = |name: &str, value| (name.to_owned(), Port::new(value, true));
    let variant = |tag: &str, leaf| {
        let child = ty(K::Record(vec![field(leaf, T::builtin(P::Integer))]));
        let parent = ty(K::Record(vec![field("child", child)]));
        ty(K::Record(vec![
            field("tag", ty(K::Enum(vec![tag.into()]))),
            field("parent", parent),
        ]))
    };
    let union = ty(K::Union(vec![variant("a", "x"), variant("b", "y")]));
    for (tag, visible, hidden) in [("a", "x", "y"), ("b", "y", "x")] {
        let raw = format!(r#"{{"tag":"{tag}","parent":{{"child":{{"x":1,"y":2}}}}}}"#);
        let doc = JsonDocument::new(raw.as_bytes(), &limits).unwrap();
        let read = |key| {
            let path = ["parent", "child", key].map(|s| PathStep::Field(s.into()));
            project_typed_value(doc.value(), &union, &path, None, &limits, &POLICY).map(|r| r.value)
        };
        let expected = if tag == "a" {
            1
        } else {
            2
        };
        assert_eq!(
            read(visible),
            Ok(ResultValue::Present(Value::Integer(expected)))
        );
        assert_eq!(read(hidden), Ok(ResultValue::Absent));
        assert_eq!(read("undeclared"), Err(Error::InvalidProjection));
    }
}

#[test]
fn json_and_map_lookup_charge_utf8_key_bytes_at_each_search_level() {
    let limits = Limits::default();
    let json = T::builtin(P::Json);
    let map = T::new(K::Map(Box::new(json.clone())), TypeContext::Value, &limits).unwrap();
    let root = JsonDocument::new(
        r#"{"a":[null],"π":[null],"b":[null],"c":[null]}"#.as_bytes(),
        &limits,
    )
    .unwrap();
    for ty in [&json, &map] {
        let read = |name: &str, index| {
            let path = [PathStep::Field(name.into()), PathStep::Index(index)];
            project_typed_value(root.value(), ty, &path, None, &limits, &POLICY)
        };
        let ascii = read("a", 0).unwrap();
        let multi = read("π", 0).unwrap();
        assert_eq!(multi.value, ResultValue::Present(Value::Null));
        assert_eq!(ascii.value, multi.value);
        assert_eq!(multi.usage.steps, ascii.usage.steps + 3);
        for (key, index) in [("missing", 0), ("π", 1)] {
            assert!(matches!(read(key, index), Err(Error::InvalidProjection)));
        }
    }
}

#[test]
fn record_lookup_charges_the_declared_width_even_for_sparse_values() {
    let limits = Limits::default();
    let root = JsonDocument::new(r#"{"a":1,"π":1}"#.as_bytes(), &limits).unwrap();
    let fields =
        ["a", "b", "c", "π"].map(|name| (name.into(), Port::new(T::builtin(P::Integer), false)));
    let record = T::new(K::Record(fields.into()), TypeContext::Value, &limits).unwrap();
    let read = |name: &str| {
        project_typed_value(
            root.value(),
            &record,
            &[PathStep::Field(name.into())],
            None,
            &limits,
            &POLICY,
        )
        .unwrap()
    };
    let ascii = read("a");
    let unicode = read("π");
    assert_eq!(unicode.value, ResultValue::Present(Value::Integer(1)));
    assert_eq!(ascii.value, unicode.value);
    // Declaration scan adds three visits and four key bytes (b, c, π).
    // Selection compares one additional UTF-8 byte at each of three levels.
    assert_eq!(unicode.usage.steps, ascii.usage.steps + 7 + 3);
    assert_eq!(read("c").value, ResultValue::Absent);
}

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
