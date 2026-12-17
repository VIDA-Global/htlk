use super::*;

#[test]
fn failed_outcomes_and_byte_literals_are_bounded_before_copying_their_payloads() {
    let limits = &Limits::default();
    let node: Identifier = "worker".parse().unwrap();
    let mut frame = EvaluationFrame::default();
    let code = "E_SAMPLE".to_owned();
    let message = "π".repeat(16);
    frame
        .set_outcome(
            node.clone(),
            EvaluationOutcome::Failed {
                code: code.clone(),
                message: message.clone(),
            },
            limits,
        )
        .unwrap();
    let record = Map::try_from_entries([
        ("code".into(), Value::Text(code)),
        ("message".into(), Value::Text(message)),
    ])
    .unwrap();
    let bytes = vec![0xab; 24];
    for (expression, expected) in [
        (expr(E::Error(node)), Value::Map(record)),
        (
            Expression::literal(L::Bytes(bytes.clone())),
            Value::Bytes(bytes),
        ),
    ] {
        let size = htlk_cbor::encode(&expected, limits).unwrap().len() as u64;
        let mut policy = EvaluatorLimits {
            max_output_bytes: size,
            ..POLICY
        };
        let result = evaluate(
            &expression,
            ExpressionContext::ScopePostconditions,
            &frame,
            limits,
            &policy,
        )
        .unwrap();
        assert_eq!(result.value, Present(expected));
        policy.max_output_bytes -= 1;
        let mut meter = EvaluationMeter::new(&policy, limits).unwrap();
        assert_eq!(
            run(&expression, &frame, &mut meter, 1, None),
            Err(Error::Limit("output bytes"))
        );
        assert_eq!(
            meter.usage().steps,
            1,
            "only the expression visit may be spent"
        );
        assert_eq!(meter.usage().value_bytes, 0);
    }
}

#[test]
fn projected_lookup_charges_the_reference_and_path_tables_independently() {
    let limits = &Limits::default();
    let mut frame = EvaluationFrame::default();
    let reference = ValueReference::Output {
        node: "worker".parse().unwrap(),
        port: "result".parse().unwrap(),
    };
    let path = |i| vec![PathStep::Field("π".into()), PathStep::Index(i)];
    for i in 0..4 {
        frame
            .bind(reference.clone(), path(i), Ok(Pending), limits)
            .unwrap();
    }
    let check = |frame: &EvaluationFrame, expected| {
        let mut meter = EvaluationMeter::new(&POLICY, limits).unwrap();
        assert_eq!(frame.resolve(&reference, &path(2), &mut meter), Ok(Pending));
        assert_eq!(meter.usage().collection_visits, 1);
        assert_eq!(meter.usage().steps, expected);
    };
    // One binding visit; four paths cost three comparisons of ten bytes.
    check(&frame, 1 + 12 + 30);
    let other = ValueReference::Input("unused".parse().unwrap());
    frame
        .bind(other, vec![], Err(Error::UnknownReference), limits)
        .unwrap();
    check(&frame, 1 + 24 + 30);
}
