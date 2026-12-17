use super::*;
mod obligations;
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
fn callback_dispatch_requires_both_arities_and_charges_for_the_complete_lookup_table() {
    let limits = Limits::default();
    let library = Digest::from_bytes([7; 32]);
    let port = Port::new(T::builtin(BuiltinType::Boolean), true);
    let signature = |count| {
        T::new(
            K::Function {
                parameters: vec![port.clone(); count],
                returns: Box::new(port.clone()),
            },
            TypeContext::Signature,
            &limits,
        )
        .unwrap()
    };
    let callback = |index| crate::ExpressionCallbackType {
        expression_path: vec![index],
        argument_index: index,
        library,
        name: "apply".parse().unwrap(),
        signature: signature(1),
    };
    let mut call = crate::ExpressionCallType {
        expression_path: vec![],
        library,
        name: "outer".parse().unwrap(),
        parameters: vec![Port::new(signature(1), true); 4],
        returns: port.clone(),
        callbacks: (0..4).map(callback).collect(),
    };
    let invoke = |call: &crate::ExpressionCallType, index| {
        let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
        let result = call.invoke_callback(
            index,
            &[V::Present(Value::Bool(true))],
            &EvaluationFrame::default(),
            None,
            &mut meter,
        );
        (result, meter.usage().steps)
    };
    // One entry charge and three levels of lookup, before inspecting any port.
    assert_eq!(invoke(&call, 4), (Err(Error::UnknownFunction), 4));
    assert_eq!(invoke(&call, 3).0, Err(Error::UnknownFunction));
    call.callbacks[0].signature = signature(2);
    call.parameters[1] = Port::new(signature(2), true);
    for index in [0, 1] {
        assert_eq!(invoke(&call, index).0, Err(Error::OperandType));
    }
}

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

fn selected_schema() -> (
    NativeSchemas,
    ExpressionTypeEnvironment,
    ValueReference,
    Expression,
) {
    use htlk_analyzer::{NativeSchemaOptions, SchemaCatalog, embedded_schema_base};
    let limits = Limits::default();
    let document = htlk_executable::JsonDocument::new(
        br#"{"type":"object","properties":{"flag":{"type":"boolean"}}}"#,
        &limits,
    )
    .unwrap();
    let ty = T::new(K::Schema(document.digest()), TypeContext::Value, &limits).unwrap();
    let base = embedded_schema_base(&document, &limits).unwrap();
    let catalog = SchemaCatalog::new(vec![(base, document)], &limits).unwrap();
    let schemas =
        NativeSchemas::compile(&catalog, NativeSchemaOptions::default(), &limits).unwrap();
    let mut env = ExpressionTypeEnvironment::default();
    let source = ValueReference::Input("root".parse().unwrap());
    env.references.insert(source.clone(), Port::new(ty, true));
    let root = Expression::new(
        E::Ref {
            source: source.clone(),
            path: vec![],
        },
        &limits,
    )
    .unwrap();
    let record = Expression::new(
        E::Record(vec![
            (
                "a".into(),
                Expression::literal(ScalarLiteral::Boolean(false)),
            ),
            ("selected".into(), root),
        ]),
        &limits,
    )
    .unwrap();
    (schemas, env, source, record)
}

#[test]
fn record_projection_keeps_the_selected_schema_and_restores_the_expression_path() {
    let limits = Limits::default();
    let (schemas, env, source, record) = selected_schema();
    let plan = CheckedExpression::with_schemas(
        &record,
        ExpressionContext::Eval,
        &env,
        None,
        &schemas,
        &limits,
    )
    .unwrap();
    let mut frame = EvaluationFrame::default();
    let empty = htlk_executable::JsonDocument::new(b"{}", &limits).unwrap();
    frame
        .bind(
            source,
            vec![],
            Ok(V::Present(empty.value().clone())),
            &limits,
        )
        .unwrap();
    let context = CheckedContext {
        plan: &plan,
        inner: &frame,
        schemas: Some(&schemas),
        trace: Default::default(),
    };
    let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
    let mut position = vec![];
    for (field, expected) in [
        ("flag", Ok(Some(V::Absent))),
        ("unknown", Err(Error::InvalidProjection)),
    ] {
        let path = [
            PathStep::Field("selected".into()),
            PathStep::Field(field.into()),
        ];
        assert_eq!(
            context.project_origin(&record, &mut position, &path, &mut meter),
            expected
        );
        assert!(position.is_empty());
    }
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
