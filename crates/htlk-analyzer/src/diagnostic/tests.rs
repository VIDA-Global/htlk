use super::*;
use htlk_executable::{BinaryOperator, CoreFunction, FunctionId, ScalarLiteral};

#[test]
fn child_pointers_resolve_exact_wire_operands_and_stop_before_nonexistent_children() {
    let limits = Limits::default();
    let a = Expression::literal(ScalarLiteral::Boolean(true));
    let b = Expression::literal(ScalarLiteral::Boolean(false));
    let pair = vec![a.clone(), b.clone()];
    for (kind, children) in [
        (E::Not(Box::new(a.clone())), vec![a.clone()]),
        (
            E::Binary {
                operator: BinaryOperator::And,
                left: Box::new(a.clone()),
                right: Box::new(b.clone()),
            },
            pair.clone(),
        ),
        (E::List(pair.clone()), pair.clone()),
        (
            E::Call {
                function: FunctionId::Core(CoreFunction::Length),
                arguments: vec![a.clone()],
            },
            vec![a.clone()],
        ),
        (
            E::Record(vec![("b".into(), b.clone()), ("a".into(), a.clone())]),
            pair,
        ),
    ] {
        let expression = Expression::new(kind, &limits).unwrap();
        let wire = expression.to_value(&limits).unwrap();
        for (index, child) in children.iter().enumerate() {
            let path = child_path(&expression, "", index).unwrap();
            let pointer = JsonPointer::new(&path, &limits).unwrap();
            assert_eq!(
                pointer.resolve_value(&wire).unwrap(),
                &child.to_value(&limits).unwrap()
            );
        }
        assert_eq!(child_path(&expression, "", children.len()), None);
    }
}
