use super::*;
use crate::{
    BuiltinType, EvaluationFrame, ExpressionKind as E, ScalarLiteral, TypeContext, ValueType as T,
    ValueTypeKind as K,
};
use htlk_executable::{FunctionId, FunctionSignature, Library};

const POLICY: EvaluatorLimits = EvaluatorLimits {
    max_expression_depth: 128,
    max_value_bytes: 65536,
    max_collection_visits: 100000,
    max_regex_bytes: 1024,
    max_regex_compiled_bytes: 4096,
    max_output_bytes: 65536,
    max_steps: 1000000,
};

#[test]
fn changed_library_name_or_arity_cannot_dispatch_through_an_admitted_call_site() {
    let limits = Limits::default();
    let library = Digest::from_bytes([9; 32]);
    let name: Identifier = "make".parse().unwrap();
    let port = Port::new(T::builtin(BuiltinType::Boolean), true);
    let signature = FunctionSignature::new(vec![], vec![], port, &limits).unwrap();
    let mut env = ExpressionTypeEnvironment::default();
    env.libraries.insert(
        library,
        Library::new(
            "fixture".into(),
            "1".into(),
            library,
            vec![(name.clone(), signature)],
            &limits,
        )
        .unwrap(),
    );
    let call = Expression::new(
        E::Call {
            function: FunctionId::Library {
                library,
                name: name.clone(),
            },
            arguments: vec![],
        },
        &limits,
    )
    .unwrap();
    let plan = CheckedExpression::new(&call, ExpressionContext::Eval, &env, None, &limits).unwrap();
    let context = CheckedContext {
        plan: &plan,
        inner: &EvaluationFrame::default(),
        schemas: None,
        trace: Default::default(),
    };
    let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
    for (id, function, args) in [
        (Digest::from_bytes([8; 32]), name.clone(), vec![]),
        (library, "other".parse().unwrap(), vec![]),
        (
            library,
            name.clone(),
            vec![EvaluationArgument::Value(V::Absent)],
        ),
    ] {
        assert_eq!(
            context.call_at(&call, id, &function, &args, &mut meter),
            Err(Error::UnresolvedType)
        );
    }
    assert_eq!(
        context
            .boundary(library, &name, 0, &mut meter)
            .unwrap()
            .name,
        name
    );
}

#[test]
fn projection_joins_count_indices_and_utf8_field_storage_before_allocating() {
    let limits = Limits {
        max_document_bytes: 2 * size_of::<PathStep>() + 2,
        ..Default::default()
    };
    let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
    let index = PathStep::Index(3);
    let field = PathStep::Field("é".into());
    assert_eq!(
        joined_path(
            std::slice::from_ref(&index),
            std::slice::from_ref(&field),
            &mut meter
        )
        .unwrap(),
        [index.clone(), field]
    );
    assert_eq!(
        joined_path(&[index], &[PathStep::Field("éx".into())], &mut meter),
        Err(Error::Limit("schema projection path"))
    );
}

#[test]
fn missing_structural_members_do_not_alias_an_existing_schema_origin() {
    let limits = Limits::default();
    let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
    let env = ExpressionTypeEnvironment::default();
    let value = Expression::literal(ScalarLiteral::Boolean(true));
    let plan =
        CheckedExpression::new(&value, ExpressionContext::Eval, &env, None, &limits).unwrap();
    let context = CheckedContext {
        plan: &plan,
        inner: &EvaluationFrame::default(),
        schemas: None,
        trace: Default::default(),
    };
    let list = Expression::new(E::List(vec![value.clone()]), &limits).unwrap();
    let record = Expression::new(E::Record(vec![("item".into(), value.clone())]), &limits).unwrap();
    for origin in [&list, &record] {
        let mut position = vec![2];
        for step in [PathStep::Index(1), PathStep::Field("other".into())] {
            assert_eq!(
                context.project_origin(origin, &mut position, &[step], &mut meter),
                Ok(None)
            );
            assert_eq!(position, [2]);
        }
    }
}

#[test]
fn schema_union_retention_charges_only_present_roots_and_fails_atomically() {
    let limits = Limits {
        max_document_bytes: 1024,
        ..Default::default()
    };
    let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
    let env = ExpressionTypeEnvironment::default();
    let expression = Expression::literal(ScalarLiteral::Boolean(true));
    let plan =
        CheckedExpression::new(&expression, ExpressionContext::Eval, &env, None, &limits).unwrap();
    let context = CheckedContext {
        plan: &plan,
        inner: &EvaluationFrame::default(),
        schemas: None,
        trace: Default::default(),
    };
    let ty = |kind| T::new(kind, TypeContext::Value, &limits).unwrap();
    let union = ty(K::Union(vec![
        T::builtin(BuiltinType::Null),
        ty(K::Schema(Digest::from_bytes([1; 32]))),
    ]));
    let mut node = plan.analysis().nodes()[0].clone();
    context
        .retain_schema_root(
            &expression,
            &node,
            &V::Present(Value::Bool(true)),
            &mut meter,
        )
        .unwrap();
    node.port = Port::new(union, false);
    context
        .retain_schema_root(&expression, &node, &V::Absent, &mut meter)
        .unwrap();
    assert!(context.trace.borrow().values.is_empty());
    let large = V::Present(Value::Text("a".repeat(1000)));
    assert_eq!(
        context.retain_schema_root(&expression, &node, &large, &mut meter),
        Err(Error::Limit("schema provenance"))
    );
    assert_eq!(context.trace.borrow().bytes, 0);
    context
        .retain_schema_root(&expression, &node, &V::Present(Value::Null), &mut meter)
        .unwrap();
    assert_eq!(context.trace.borrow().values[&Vec::new()].1, Value::Null);
}
