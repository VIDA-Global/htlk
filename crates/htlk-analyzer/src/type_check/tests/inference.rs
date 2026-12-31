use super::*;

fn expression(kind: E) -> Expression {
    Expression::new(kind, &Limits::default()).unwrap()
}

#[test]
fn enclosing_depth_is_charged_once_per_operand_without_charging_siblings_twice() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits {
        max_depth: 32,
        ..Default::default()
    };
    let flag = || Expression::literal(L::Boolean(true));
    for kind in [
        E::Not(Box::new(flag())),
        E::Binary {
            operator: B::And,
            left: Box::new(flag()),
            right: Box::new(flag()),
        },
        E::Record(vec![("a".into(), flag()), ("b".into(), flag())]),
        E::List(vec![flag(), flag()]),
        E::Get {
            value: Box::new(expression(E::Record(vec![("flag".into(), flag())]))),
            path: vec![PathStep::Field("flag".into())],
        },
    ] {
        let height = if matches!(kind, E::Get { .. }) {
            2
        } else {
            1
        };
        let expr = expression(kind);
        let infer = |depth| {
            let mut checker =
                Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
            checker.infer(&expr, &[], depth)
        };
        infer(32 - height).unwrap();
        assert_eq!(
            infer(33 - height),
            Err(ExpressionTypeError::LimitExceeded {
                limit: LimitKind::Depth,
                maximum: 32,
            })
        );
    }
}

#[test]
fn unrelated_siblings_do_not_increase_a_subtrees_schema_origin_work() {
    let mut env = ExpressionTypeEnvironment::default();
    let source = ValueReference::Input("optional".parse().unwrap());
    env.references
        .insert(source.clone(), Port::new(T::builtin(P::Boolean), false));
    let optional = expression(E::Ref { source, path: vec![] });
    let list = expression(E::List(vec![optional.clone(), optional]));
    let limits = Limits::default();
    let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let mut costs = Vec::new();
    for index in 0..3 {
        let before = checker.work;
        checker.infer(&list, &[index], 1).unwrap();
        costs.push(checker.work - before);
    }
    assert_eq!(checker.checks.len(), 6);
    assert_eq!(costs, vec![costs[0]; 3]);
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
        expression(E::Ref { source, path: vec![] }),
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

#[test]
fn exact_literal_admission_never_crosses_limits_or_flags() {
    let mut cache = LiteralChecks::default();
    let key = ("abc".to_string(), "i".to_string());
    let options = crate::RegexOptions::default();
    cache.validate(&key, options).unwrap();
    cache.validate(&key, options).unwrap();
    assert_eq!(cache.entries.len(), 1);
    assert!(
        cache
            .validate(
                &key,
                crate::RegexOptions {
                    max_pattern_bytes: 2,
                    ..options
                }
            )
            .is_err()
    );
    assert!(
        cache
            .validate(&("abc".into(), "invalid".into()), options)
            .is_err()
    );
    assert_eq!(cache.entries.len(), 1);
}

#[test]
fn repeated_builtin_references_pay_the_original_signature_charge() {
    let limits = Limits::default();
    let env = ExpressionTypeEnvironment::default();
    let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let mut charged = 0;
    for kind in [P::String, P::Boolean, P::Json, P::Json, P::Boolean] {
        let ty = T::builtin(kind);
        checker.charge_type(&ty).unwrap();
        charged += ty.encode(TypeContext::Signature, &limits).unwrap().len();
        assert_eq!(checker.bytes, charged);
    }
}
