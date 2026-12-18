use super::*;
use EvaluationError as Error;
use EvaluationValue::{Absent, Pending, Present};
mod budgets;
mod projection;

const POLICY: EvaluatorLimits = EvaluatorLimits {
    max_expression_depth: 64,
    max_value_bytes: 65536,
    max_collection_visits: 10000,
    max_regex_bytes: 256,
    max_regex_compiled_bytes: 65536,
    max_output_bytes: 65536,
    max_steps: 1000000,
};

fn expr(kind: E) -> Expression {
    Expression::new(kind, &Limits::default()).unwrap()
}

fn eval(expression: &Expression, frame: &EvaluationFrame) -> Evaluated {
    evaluate(
        expression,
        ExpressionContext::Eval,
        frame,
        &Limits::default(),
        &POLICY,
    )
    .map(|r| r.value)
}

fn pair(operator: B, left: Expression, right: Expression) -> Expression {
    expr(E::Binary {
        operator,
        left: Box::new(left),
        right: Box::new(right),
    })
}

#[test]
fn logical_operators_read_the_right_operand_only_when_the_left_requires_it() {
    let source = ValueReference::Input("right".parse().unwrap());
    let right = expr(E::Ref {
        source: source.clone(),
        path: vec![],
    });
    let mut frame = EvaluationFrame::default();
    for (op, decisive) in [(B::And, false), (B::Or, true)] {
        let check = |left| {
            eval(
                &pair(op, Expression::literal(L::Boolean(left)), right.clone()),
                &frame,
            )
        };
        assert_eq!(check(decisive), Ok(Present(Value::Bool(decisive))));
        assert_eq!(check(!decisive), Err(Error::UnknownReference));
    }
    for (state, expected) in [
        (Pending, Ok(Pending)),
        (Absent, Err(Error::AbsentOperand)),
        (Present(Value::Bool(false)), Ok(Present(Value::Bool(true)))),
    ] {
        frame
            .bind(
                source.clone(),
                vec![],
                Ok(state.clone()),
                &Limits::default(),
            )
            .unwrap();
        assert_eq!(
            eval(&expr(E::Not(Box::new(right.clone()))), &frame),
            expected
        );
        for (op, left) in [(B::And, true), (B::Or, false)] {
            let expression = pair(op, Expression::literal(L::Boolean(left)), right.clone());
            let actual = eval(&expression, &frame);
            if state == Absent {
                assert_eq!(actual, Err(Error::AbsentOperand));
            } else {
                assert_eq!(actual, Ok(state.clone()));
            }
        }
    }
}

#[test]
fn comparisons_keep_null_equality_separate_from_order_and_do_not_coerce_scalars() {
    use L::{Boolean, Integer, Null, String as Text};
    let check = |op, left, right| {
        eval(
            &pair(op, Expression::literal(left), Expression::literal(right)),
            &EvaluationFrame::default(),
        )
    };
    for (op, left, right, expected) in [
        (B::Eq, Null, Null, true),
        (B::Ne, Null, Integer(0), true),
        (B::Eq, Boolean(false), Null, false),
        (B::Lt, Integer(i64::MIN), Integer(i64::MAX), true),
        (B::Le, Integer(1), Integer(1), true),
        (B::Gt, Text("π".into()), Text("z".into()), true),
        (B::Ge, Text("a".into()), Text("aa".into()), false),
    ] {
        assert_eq!(check(op, left, right), Ok(Present(Value::Bool(expected))));
    }
    for (op, left, right) in [
        (B::Lt, Null, Null),
        (B::Ge, Boolean(false), Boolean(true)),
        (B::Eq, Integer(1), Text("1".into())),
    ] {
        assert_eq!(check(op, left, right), Err(Error::OperandType));
    }
}
