use super::*;

const LIBRARY: Digest = Digest::from_bytes([9; 32]);

fn fixture() -> ExpressionTypeEnvironment {
    let limits = &Limits::default();
    let flag = Port::new(T::builtin(P::Boolean), true);
    let callback = Port::new(
        ty(K::Function {
            parameters: vec![flag.clone()],
            returns: Box::new(flag.clone()),
        }),
        true,
    );
    let apply =
        FunctionSignature::new(vec![], vec![flag.clone(), callback], flag.clone(), limits).unwrap();
    let predicate = FunctionSignature::new(vec![], vec![flag.clone()], flag, limits).unwrap();
    let functions = [
        ("use_short", apply.clone()),
        ("use_longer", apply),
        ("p", predicate.clone()),
        ("predicate", predicate),
    ]
    .map(|(name, sig)| (name.parse().unwrap(), sig));
    let mut env = ExpressionTypeEnvironment::default();
    env.libraries.insert(
        LIBRARY,
        Library::new(
            "callbacks".into(),
            "1".into(),
            LIBRARY,
            functions.into(),
            limits,
        )
        .unwrap(),
    );
    env
}

fn callback(name: &str) -> Expression {
    Expression::new(
        E::FunctionRef {
            library: LIBRARY,
            name: name.parse().unwrap(),
        },
        &Limits::default(),
    )
    .unwrap()
}

#[test]
fn nested_call_preserves_callback_identity_without_admitting_a_callable_value() {
    let env = fixture();
    let limits = &Limits::default();
    let analyze = |value| {
        let call = Expression::new(
            E::Call {
                function: FunctionId::Library {
                    library: LIBRARY,
                    name: "use_short".parse().unwrap(),
                },
                arguments: vec![value, callback("predicate")],
            },
            limits,
        )
        .unwrap();
        let nested = Expression::new(E::Not(Box::new(call)), limits).unwrap();
        check_expression(&nested, ExpressionContext::Eval, &env, None, limits)
    };
    let plan = analyze(Expression::literal(L::Boolean(true))).unwrap();
    let [call] = plan.calls.as_slice() else {
        panic!()
    };
    assert_eq!(call.expression_path, [0]);
    let [reference] = call.callbacks.as_slice() else {
        panic!()
    };
    assert_eq!(reference.argument_index, 1);
    assert_eq!(reference.expression_path, [0, 1]);
    assert_eq!(reference.library, LIBRARY);
    assert_eq!(reference.name.as_str(), "predicate");
    let callable: Vec<_> = plan.nodes.iter().filter(|n| n.callable).collect();
    assert_eq!(callable.len(), 1);
    assert_eq!(callable[0].expression_path, reference.expression_path);
    assert_eq!(callable[0].port.value_type(), &reference.signature);
    assert!(
        plan.nodes
            .iter()
            .any(|n| n.expression_path == [0, 0] && !n.callable)
    );
    assert_eq!(
        analyze(callback("p")),
        Err(ExpressionTypeError::CallableAsValue)
    );
}

#[test]
fn call_inference_charges_names_by_byte_and_descends_into_each_value_argument() {
    let env = fixture();
    let limits = &Limits::default();
    let cost = |name: &str, predicate, depth| {
        let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), limits);
        let args = [Expression::literal(L::Boolean(true)), callback(predicate)];
        checker.call(LIBRARY, &name.parse().unwrap(), &args, &[], depth)?;
        Ok(checker.bytes)
    };
    let baseline = cost("use_short", "p", 0).unwrap();
    assert_eq!(cost("use_longer", "p", 0), Ok(baseline + 1));
    assert_eq!(cost("use_short", "predicate", 0), Ok(baseline + 8));
    assert_eq!(
        cost("use_short", "p", limits.max_depth),
        Err(ExpressionTypeError::LimitExceeded {
            limit: LimitKind::Depth,
            maximum: limits.max_depth,
        })
    );
}
