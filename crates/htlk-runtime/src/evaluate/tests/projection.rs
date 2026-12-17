use super::*;

#[test]
fn sparse_records_charge_declared_and_present_field_searches_separately() {
    let optional = expr(E::Ref {
        source: ValueReference::Input("optional".parse().unwrap()),
        path: vec![],
    });
    let null = Expression::literal(L::Null);
    let origin = expr(E::Record(vec![
        ("a".into(), optional.clone()),
        ("b".into(), null.clone()),
        ("c".into(), optional),
        ("π".into(), null),
    ]));
    let value = Value::Map(
        Map::try_from_entries([("b".into(), Value::Null), ("π".into(), Value::Null)]).unwrap(),
    );
    let limits = Limits::default();
    let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
    let frame = EvaluationFrame::default();
    let path = [PathStep::Field("π".into())];
    assert_eq!(
        frame.project(&origin, &value, &path, &mut meter),
        Ok(Present(Value::Null))
    );
    // One visit, three declaration comparisons, two map comparisons and one CBOR byte.
    assert_eq!(meter.usage().steps, 1 + 2 * (3 + 2) + 1);
    assert_eq!(meter.usage().collection_visits, 1);
    assert_eq!(meter.usage().value_bytes, 1);
}

#[test]
fn projection_counts_the_projected_expression_once_at_any_parent_depth() {
    let mut expression = expr(E::Get {
        value: Box::new(expr(E::List(vec![Expression::literal(L::Boolean(true))]))),
        path: vec![PathStep::Index(0)],
    });
    for depth in 3..=5 {
        let check = |max_expression_depth| {
            evaluate(
                &expression,
                ExpressionContext::Eval,
                &EvaluationFrame::default(),
                &Limits::default(),
                &EvaluatorLimits {
                    max_expression_depth,
                    ..POLICY
                },
            )
            .map(|result| result.value)
        };
        assert_eq!(check(depth), Ok(Present(Value::Bool(depth != 4))));
        assert_eq!(check(depth - 1), Err(Error::Limit("expression depth")));
        expression = expr(E::Not(Box::new(expression)));
    }
}

#[test]
fn declared_absence_is_distinct_from_unknown_members_and_invalid_indices() {
    let source = ValueReference::Input("input".parse().unwrap());
    let mut frame = EvaluationFrame::default();
    frame
        .bind(source.clone(), vec![], Ok(Absent), &Limits::default())
        .unwrap();
    let optional = expr(E::Ref {
        source,
        path: vec![],
    });
    let record = expr(E::Record(vec![
        ("a".into(), optional),
        ("b".into(), Expression::literal(L::Integer(42))),
    ]));
    let list = expr(E::List(vec![record]));
    let read = |index, name: &str, deeper| {
        let mut path = vec![PathStep::Index(index), PathStep::Field(name.into())];
        if deeper {
            path.push(PathStep::Index(0));
        }
        eval(
            &expr(E::Get {
                value: Box::new(list.clone()),
                path,
            }),
            &frame,
        )
    };
    assert_eq!(read(0, "a", false), Ok(Absent));
    assert_eq!(read(0, "a", true), Err(Error::AbsentOperand));
    assert_eq!(read(0, "b", false), Ok(Present(Value::Integer(42))));
    assert_eq!(read(1, "b", false), Err(Error::InvalidProjection));
    assert_eq!(read(0, "c", false), Err(Error::InvalidProjection));
}
