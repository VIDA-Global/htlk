use super::*;

fn expression(kind: E) -> Expression {
    Expression::new(kind, &Limits::default()).unwrap()
}

#[test]
fn child_error_is_present_and_nullable_and_a_projection_requires_a_runtime_check() {
    let mut env = ExpressionTypeEnvironment::default();
    let name: Identifier = "worker".parse().unwrap();
    let error = expression(E::Error(name.clone()));
    let analyze = |env: &ExpressionTypeEnvironment, expr: &Expression| {
        check_expression(
            expr,
            ExpressionContext::ScopePostconditions,
            env,
            None,
            &Limits::default(),
        )
    };
    assert_eq!(
        analyze(&env, &error),
        Err(ExpressionTypeError::UnknownOutcome)
    );
    env.outcomes.insert(name);
    let result = analyze(&env, &error).unwrap();
    let union = ty(K::Union(vec![T::builtin(P::Error), T::builtin(P::Null)]));
    assert_eq!(result.result(), &Port::new(union.clone(), true));
    let code = expression(E::Get {
        value: Box::new(error),
        path: vec![PathStep::Field("code".into())],
    });
    let analysis = analyze(&env, &code).unwrap();
    assert!(analysis.checks_at(&[]).iter().any(|check| matches!(&check.kind,RuntimeTypeCheckKind::Projection{source,step:PathStep::Field(field),..} if source==&union && field=="code")));
    assert!(analysis.nodes().iter().all(|node| !node.schema_derived));
}

#[test]
fn list_elements_keep_distinct_types_and_require_presence_only_for_optional_inputs() {
    let mut env = ExpressionTypeEnvironment::default();
    let source = ValueReference::Input("label".parse().unwrap());
    env.references
        .insert(source.clone(), Port::new(T::builtin(P::String), false));
    let list = expression(E::List(vec![
        Expression::literal(L::Integer(2)),
        expression(E::Ref {
            source,
            path: vec![],
        }),
        Expression::literal(L::Integer(3)),
    ]));
    let analysis = check_expression(
        &list,
        ExpressionContext::Eval,
        &env,
        None,
        &Limits::default(),
    )
    .unwrap();
    let item = ty(K::Union(vec![
        T::builtin(P::Integer),
        T::builtin(P::String),
    ]));
    assert_eq!(
        analysis.result(),
        &Port::new(ty(K::List(Box::new(item))), true)
    );
    assert_eq!(analysis.runtime_checks().len(), 1);
    assert!(matches!(
        analysis.checks_at(&[1]),
        [RuntimeTypeCheck {
            kind: RuntimeTypeCheckKind::Present,
            ..
        }]
    ));
    assert!(analysis.nodes().iter().all(|node| !node.schema_derived));
}

#[test]
fn malformed_regex_and_callable_metadata_cannot_be_inferred_as_values() {
    let analyze = |kind| {
        check_expression(
            &expression(kind),
            ExpressionContext::Eval,
            &Default::default(),
            None,
            &Limits::default(),
        )
    };
    let regex = |pattern: &str| E::Regex {
        pattern: pattern.into(),
        flags: "i".into(),
    };
    assert!(matches!(
        analyze(regex("[")),
        Err(ExpressionTypeError::Regex(_))
    ));
    assert_eq!(
        analyze(regex("[a]")).unwrap().result(),
        &Port::new(T::builtin(P::Regex), true)
    );
    let function = E::FunctionRef {
        library: Digest::from_bytes([1; 32]),
        name: "map".parse().unwrap(),
    };
    assert_eq!(analyze(function), Err(ExpressionTypeError::CallableAsValue));
}
