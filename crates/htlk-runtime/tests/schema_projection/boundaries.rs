use super::*;
use htlk_executable::{BuiltinType, TypeContext, ValueType as T, ValueTypeKind as K};

#[test]
fn paths_check_schema_identity_depth_index_representation_and_cumulative_bytes() {
    let (schemas, id) = compile("{}");
    let limits = Limits {
        max_document_bytes: 1024,
        ..Default::default()
    };
    let admit = |path: &[PathStep]| SchemaProjection::new(&schemas, id, path, &limits);
    assert!(matches!(
        SchemaProjection::new(&schemas, Digest::from_bytes([0; 32]), &[], &limits),
        Err(Error::UnresolvedType)
    ));
    let exact = [
        PathStep::Index(i64::MAX as u64),
        PathStep::Field("a".repeat(998)),
    ];
    let projection = admit(&exact).unwrap();
    assert_eq!(projection.path(), exact);
    assert_eq!(projection.schema(), id);
    assert!(matches!(
        admit(&[PathStep::Index(i64::MAX as u64 + 1)]),
        Err(Error::InvalidProjection)
    ));
    for path in [
        vec![PathStep::Field("a".repeat(1025))],
        vec![PathStep::Index(0), PathStep::Field("a".repeat(999))],
        vec![PathStep::Index(0); limits.max_depth + 1],
    ] {
        assert!(matches!(
            admit(&path),
            Err(Error::Limit("schema projection path"))
        ));
    }
}

#[test]
fn schema_union_projects_only_matching_roots_and_preserves_absence_vs_invalid_paths() {
    let (schemas, id) = compile(r#"{"type":"object","properties":{"item":{"type":"boolean"}}}"#);
    let limits = Limits::default();
    let ty = |kind| T::new(kind, TypeContext::Value, &limits).unwrap();
    let union = ty(K::Union(vec![
        T::builtin(BuiltinType::Null),
        ty(K::Schema(id)),
    ]));
    let project = |value: &Value, path: &[PathStep]| {
        project_typed_value(value, &union, path, Some(&schemas), &limits, &policy())
            .map(|r| r.value)
    };
    let item = PathStep::Field("item".into());
    let path = std::slice::from_ref(&item);
    assert_eq!(
        project(&object(vec![("item", Value::Bool(false))]), path),
        Ok(V::Present(Value::Bool(false)))
    );
    assert_eq!(project(&object(vec![]), path), Ok(V::Absent));
    assert_eq!(
        project(&object(vec![]), &[item.clone(), PathStep::Index(0)]),
        Err(Error::AbsentOperand)
    );
    assert_eq!(
        project(&object(vec![]), &[PathStep::Index(0)]),
        Err(Error::InvalidProjection)
    );
    assert_eq!(project(&Value::Null, path), Err(Error::InvalidProjection));
    assert_eq!(project(&Value::Null, &[]), Ok(V::Present(Value::Null)));
}
