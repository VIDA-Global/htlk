use super::*;
use crate::{Port, ValueType};

const POLICY: EvaluatorLimits = EvaluatorLimits {
    max_expression_depth: 2,
    max_value_bytes: 1024,
    max_output_bytes: 1024,
    max_steps: 1024,
    max_collection_visits: 32,
    max_regex_bytes: 256,
    max_regex_compiled_bytes: 1024,
};

#[test]
fn ordinary_arguments_descend_one_level_before_evaluating_their_own_children() {
    let limits = Limits::default();
    let frame = EvaluationFrame::default();
    let value = Expression::literal(L::Boolean(false));
    let nested = Expression::new(E::Not(Box::new(value.clone())), &limits).unwrap();
    let evaluate = |arg, depth| {
        let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
        arguments(&[arg], &frame, &mut meter, depth, None)
    };
    assert_eq!(
        evaluate(value.clone(), 1).unwrap().unwrap(),
        [EvaluationArgument::Value(EvaluationValue::Present(
            Value::Bool(false)
        ))]
    );
    for (arg, depth) in [(nested, 1), (value, 2)] {
        assert_eq!(
            evaluate(arg, depth),
            Err(EvaluationError::Limit("expression depth"))
        );
    }
}

#[test]
fn callback_identity_costs_an_argument_level_and_the_complete_name_before_dispatch() {
    let library = Digest::from_bytes([7; 32]);
    let name: Identifier = "check".parse().unwrap();
    let limits = Limits::default();
    let mut meter = EvaluationMeter::new(&POLICY, &limits).unwrap();
    assert_eq!(
        callback(library, &name, 2, &mut meter),
        Err(EvaluationError::Limit("expression depth"))
    );
    assert_eq!(meter.usage().steps, 0);
    assert_eq!(
        callback(library, &name, 1, &mut meter).unwrap(),
        EvaluationArgument::Function { library, name }
    );
    assert_eq!(meter.usage().steps, 6);
}

fn render_slots(expressions: Vec<(&str, Expression)>, policy: &EvaluatorLimits) -> Evaluated {
    let limits = Limits::default();
    let mut frame = EvaluationFrame::default();
    let id = |name: &str| name.parse::<Identifier>().unwrap();
    let slot = |name| TemplatePart::Slot(id(name));
    let params = [
        ("flag", BuiltinType::Boolean),
        ("n", BuiltinType::Integer),
        ("text", BuiltinType::String),
    ]
    .map(|(key, kind)| (id(key), Port::new(ValueType::builtin(kind), true)));
    let template = PromptTemplate::new(
        params.into(),
        vec![
            slot("text"),
            TemplatePart::Text(":".into()),
            slot("n"),
            TemplatePart::Text("=".into()),
            slot("flag"),
            slot("text"),
        ],
        &limits,
    )
    .unwrap();
    let template = frame.insert_template(template, &limits).unwrap();
    let arguments = expressions
        .into_iter()
        .map(|(name, expr)| (id(name), expr))
        .collect();
    let expr = Expression::new(
        E::Render {
            template,
            arguments,
        },
        &limits,
    )
    .unwrap();
    Ok(evaluate(&expr, ExpressionContext::Eval, &frame, &limits, policy)?.value)
}

#[test]
fn repeated_slots_render_once_per_occurrence_and_charge_utf8_and_cbor_headers() {
    let args = || {
        vec![
            ("flag", Expression::literal(L::Boolean(false))),
            ("n", Expression::literal(L::Integer(i64::MIN))),
            ("text", Expression::literal(L::String("π".into()))),
        ]
    };
    let expected = "π:-9223372036854775808=falseπ";
    let mut policy = EvaluatorLimits {
        max_output_bytes: expected.len() as u64 + 2,
        ..POLICY
    };
    assert_eq!(
        render_slots(args(), &policy),
        Ok(EvaluationValue::Present(Value::Text(expected.into())))
    );
    policy.max_output_bytes -= 1;
    assert!(matches!(
        render_slots(args(), &policy),
        Err(EvaluationError::Limit(_))
    ));
    policy = EvaluatorLimits {
        max_expression_depth: 1,
        ..POLICY
    };
    assert_eq!(
        render_slots(args(), &policy),
        Err(EvaluationError::Limit("expression depth"))
    );
}

#[test]
fn template_parameter_identity_precedes_any_lookup_of_unavailable_arguments() {
    let unavailable = Expression::new(
        E::Ref {
            source: ValueReference::Input("missing".parse().unwrap()),
            path: vec![],
        },
        &Limits::default(),
    )
    .unwrap();
    for names in [
        vec!["flag", "n"],
        vec!["flag", "n", "wrong"],
        vec!["extra", "flag", "n", "text"],
    ] {
        let arguments = names
            .into_iter()
            .map(|name| (name, unavailable.clone()))
            .collect();
        assert_eq!(
            render_slots(arguments, &POLICY),
            Err(EvaluationError::TemplateArguments)
        );
    }
}
