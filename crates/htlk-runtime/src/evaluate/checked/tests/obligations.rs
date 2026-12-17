use super::*;

#[test]
fn optional_json_requires_presence_and_the_selected_scalar_type_independently() {
    let limits = &Limits::default();
    let mut env = ExpressionTypeEnvironment::default();
    let source = ValueReference::Input("input".parse().unwrap());
    env.references.insert(
        source.clone(),
        Port::new(T::builtin(BuiltinType::Json), false),
    );
    let expr = Expression::new(
        E::Ref {
            source,
            path: vec![],
        },
        limits,
    )
    .unwrap();
    let frame = EvaluationFrame::default();
    for (ty, missing, invalid) in [
        (BuiltinType::Json, Err(Error::AbsentOperand), Ok(())),
        (BuiltinType::Boolean, Ok(()), Err(Error::OperandType)),
    ] {
        let expected = Port::new(T::builtin(ty), ty == BuiltinType::Json);
        let plan = CheckedExpression::new(
            &expr,
            ExpressionContext::Eval,
            &env,
            Some(&expected),
            limits,
        )
        .unwrap();
        let ctx = CheckedContext {
            plan: &plan,
            inner: &frame,
            schemas: None,
            trace: Default::default(),
        };
        let mut meter = EvaluationMeter::new(&POLICY, limits).unwrap();
        assert_eq!(ctx.check_runtime(&V::Absent, &mut meter), missing);
        assert_eq!(
            ctx.check_runtime(&V::Present(Value::Integer(1)), &mut meter),
            invalid
        );
        ctx.check_runtime(&V::Present(Value::Bool(false)), &mut meter)
            .unwrap();
    }
}

#[test]
fn projection_obligations_require_the_pinned_schema_even_for_a_valid_scalar() {
    let limits = &Limits::default();
    let (schemas, env, source, _) = selected_schema();
    let expr = Expression::new(
        E::Ref {
            source,
            path: vec![PathStep::Field("flag".into())],
        },
        limits,
    )
    .unwrap();
    let plan = CheckedExpression::with_schemas(
        &expr,
        ExpressionContext::Eval,
        &env,
        None,
        &schemas,
        limits,
    )
    .unwrap();
    let frame = EvaluationFrame::default();
    let mut ctx = CheckedContext {
        plan: &plan,
        inner: &frame,
        schemas: None,
        trace: Default::default(),
    };
    let mut meter = EvaluationMeter::new(&POLICY, limits).unwrap();
    let flag = V::Present(Value::Bool(true));
    assert_eq!(
        ctx.check_runtime(&flag, &mut meter),
        Err(Error::UnresolvedType)
    );
    ctx.schemas = Some(&schemas);
    ctx.check_runtime(&flag, &mut meter).unwrap();
    assert_eq!(
        ctx.check_result(&expr, &V::Present(Value::Integer(1)), &mut meter),
        Err(Error::OperandType)
    );
}
