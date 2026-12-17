use super::*;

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
