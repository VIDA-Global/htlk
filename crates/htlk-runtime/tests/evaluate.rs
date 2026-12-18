//! Native evaluator behavior, state precedence, and exact resource boundaries.
use htlk_cbor::{FiniteFloat, Limits, Map, Value};
use htlk_executable::cbor as htlk_cbor;
use htlk_executable::digest::Digest;
use htlk_executable::{
    BinaryOperator as B, BuiltinType as P, CoreFunction as C, EvaluatorLimits, Expression as E,
    ExpressionContext as Context, ExpressionKind as K, FunctionId as F, Identifier, PathStep, Port,
    PromptTemplate, ScalarLiteral as S, TemplatePart, ValueReference as R, ValueType,
};
use htlk_runtime::{
    EvaluationArgument as A, EvaluationContext, EvaluationError as Err, EvaluationFrame as Frame,
    EvaluationMeter, EvaluationOutcome as Outcome, EvaluationValue as V, evaluate,
};

fn policy() -> EvaluatorLimits {
    EvaluatorLimits {
        max_expression_depth: 128,
        max_value_bytes: 65536,
        max_collection_visits: 10000,
        max_regex_bytes: 1024,
        max_regex_compiled_bytes: 4096,
        max_output_bytes: 65536,
        max_steps: 100000,
    }
}

#[test]
fn outcome_metadata_accepts_its_exact_encoded_byte_budget() {
    let node: Identifier = "worker".parse().unwrap();
    let outcome = Outcome::Failed {
        code: "x".into(),
        message: "y".into(),
    };
    // {"code":"x","message":"y"}: 1 map header + 5 + 2 + 8 + 2 bytes.
    let limits = Limits {
        max_document_bytes: 18,
        max_depth: 1,
    };
    let mut frame = Frame::default();
    frame
        .set_outcome(node.clone(), outcome.clone(), &limits)
        .unwrap();
    assert_eq!(frame.outcome(&node), Some(&outcome));
    assert!(matches!(
        frame.set_outcome(
            node.clone(),
            outcome.clone(),
            &Limits {
                max_document_bytes: 17,
                ..limits
            }
        ),
        Err(Err::Limit("outcome metadata"))
    ));
    assert_eq!(frame.outcome(&node), Some(&outcome));
}

fn expression(kind: K) -> E {
    E::new(kind, &Limits::default()).unwrap()
}

fn input(name: &str) -> E {
    expression(K::Ref {
        source: R::Input(name.parse().unwrap()),
        path: vec![],
    })
}

fn core(f: C, x: E) -> E {
    expression(K::Call {
        function: F::Core(f),
        arguments: vec![x],
    })
}

fn binary(op: B, a: E, b: E) -> E {
    expression(K::Binary {
        operator: op,
        left: Box::new(a),
        right: Box::new(b),
    })
}

fn run(e: &E, frame: &impl EvaluationContext) -> Result<V, Err> {
    Ok(evaluate(e, Context::LoopUntil, frame, &Limits::default(), &policy())?.value)
}

fn bind(frame: &mut Frame, name: &str, state: Result<V, Err>) {
    frame
        .bind(
            R::Input(name.parse().unwrap()),
            vec![],
            state,
            &Limits::default(),
        )
        .unwrap();
}

#[test]
fn raw_contexts_grant_no_native_dispatch_and_preserve_missing_pending_and_invalid_data() {
    struct DataOnly(Frame);
    impl EvaluationContext for DataOnly {
        fn resolve(
            &self,
            reference: &R,
            path: &[PathStep],
            meter: &mut EvaluationMeter<'_>,
        ) -> Result<V, Err> {
            self.0.resolve(reference, path, meter)
        }
        fn outcome(&self, node: &Identifier) -> Option<&Outcome> {
            self.0.outcome(node)
        }
        fn template(&self, id: &Digest) -> Option<&PromptTemplate> {
            self.0.template(id)
        }
    }
    let mut frame = Frame::default();
    bind(&mut frame, "missing", Ok(V::Absent));
    bind(&mut frame, "pending", Ok(V::Pending));
    bind(&mut frame, "wrong", Ok(V::Present(Value::Integer(42))));
    let context = DataOnly(frame);
    let call = expression(K::Call {
        function: F::Library {
            library: Digest::from_bytes([9; 32]),
            name: "unlinked".parse().unwrap(),
        },
        arguments: vec![],
    });
    assert_eq!(run(&call, &context), Err(Err::UnknownFunction));
    for (name, expected) in [
        ("missing", Err(Err::AbsentOperand)),
        ("pending", Ok(V::Pending)),
        ("wrong", Err(Err::OperandType)),
    ] {
        assert_eq!(
            run(&expression(K::Not(Box::new(input(name)))), &context),
            expected
        );
        let projection = expression(K::Get {
            value: Box::new(input(name)),
            path: vec![PathStep::Field("field".into())],
        });
        assert_eq!(
            run(&projection, &context),
            if name == "wrong" {
                Err(Err::InvalidProjection)
            } else {
                expected.clone()
            }
        );
    }
    assert_eq!(
        run(&expression(K::List(vec![input("pending")])), &context),
        Ok(V::Pending)
    );
    assert_eq!(
        run(
            &expression(K::Record(vec![("field".into(), input("pending"))])),
            &context
        ),
        Ok(V::Pending)
    );
    assert!(matches!(
        htlk_runtime::evaluate_condition(
            &input("missing"),
            Context::LoopUntil,
            &context,
            &Limits::default(),
            &policy()
        ),
        Err(Err::AbsentOperand)
    ));
    for (name, expected) in [
        ("missing", Err(Err::AbsentOperand)),
        ("pending", Ok(V::Pending)),
    ] {
        let reference = expression(K::Ref {
            source: R::Input(name.parse().unwrap()),
            path: vec![PathStep::Field("member".into())],
        });
        assert_eq!(run(&reference, &context), expected);
        assert_eq!(run(&core(C::Length, input(name)), &context), expected);
        assert_eq!(
            run(
                &binary(B::Eq, E::literal(S::Integer(1)), input(name)),
                &context
            ),
            expected
        );
    }
    assert_eq!(
        run(
            &binary(B::And, input("wrong"), E::literal(S::Boolean(true))),
            &context
        ),
        Err(Err::OperandType)
    );
    let foreign = expression(K::Ref {
        source: R::ScopeOutput("value".parse().unwrap()),
        path: vec![],
    });
    assert!(matches!(
        evaluate(
            &foreign,
            Context::Preconditions,
            &context,
            &Limits::default(),
            &policy()
        ),
        Err(Err::Expression(_))
    ));
}

#[test]
fn collection_lengths_nonfailure_outcomes_and_boolean_templates_remain_exact() {
    let mut frame = Frame::default();
    for value in [
        Value::Array(vec![Value::Null, Value::Bool(false)]),
        Value::Map(
            Map::try_from_entries([("a".into(), Value::Null), ("b".into(), Value::Null)]).unwrap(),
        ),
    ] {
        bind(&mut frame, "collection", Ok(V::Present(value)));
        assert_eq!(
            run(&core(C::Length, input("collection")), &frame),
            Ok(V::Present(Value::Integer(2)))
        );
    }
    let node: Identifier = "child".parse().unwrap();
    for (outcome, status) in [
        (Outcome::Succeeded, "succeeded"),
        (Outcome::Skipped, "skipped"),
        (Outcome::Cancelled, "cancelled"),
    ] {
        frame
            .set_outcome(node.clone(), outcome, &Limits::default())
            .unwrap();
        assert_eq!(
            run(&expression(K::Status(node.clone())), &frame),
            Ok(V::Present(Value::Text(status.into())))
        );
        assert_eq!(
            run(&expression(K::Error(node.clone())), &frame),
            Ok(V::Present(Value::Null))
        );
    }
    let template = PromptTemplate::new(
        vec![(
            "flag".parse().unwrap(),
            Port::new(ValueType::builtin(P::Boolean), true),
        )],
        vec![TemplatePart::Slot("flag".parse().unwrap())],
        &Limits::default(),
    )
    .unwrap();
    let id = template.digest(&Limits::default()).unwrap();
    frame.insert_template(template, &Limits::default()).unwrap();
    let render = expression(K::Render {
        template: id,
        arguments: vec![("flag".parse().unwrap(), E::literal(S::Boolean(false)))],
    });
    assert_eq!(
        run(&render, &frame),
        Ok(V::Present(Value::Text("false".into())))
    );
}

#[test]
fn owned_reference_roles_and_index_paths_do_not_alias_each_other() {
    let limits = Limits::default();
    let mut frame = Frame::default();
    let references = [
        R::Input("value".parse().unwrap()),
        R::ScopeOutput("value".parse().unwrap()),
        R::Carried("value".parse().unwrap()),
        R::Output {
            node: "value".parse().unwrap(),
            port: "value".parse().unwrap(),
        },
    ];
    for (index, reference) in references.iter().enumerate() {
        frame
            .bind(
                reference.clone(),
                vec![PathStep::Index(0)],
                Ok(V::Present(Value::Integer(index as i64))),
                &limits,
            )
            .unwrap();
    }
    for (index, reference) in references.iter().enumerate() {
        let expression = expression(K::Ref {
            source: reference.clone(),
            path: vec![PathStep::Index(0)],
        });
        assert_eq!(
            run(&expression, &frame),
            Ok(V::Present(Value::Integer(index as i64)))
        );
    }
}

#[test]
fn template_headers_and_argument_coverage_are_bounded_without_changing_text() {
    let limits = Limits::default();
    for size in [256, 65536] {
        let text = "x".repeat(size);
        let template =
            PromptTemplate::new(vec![], vec![TemplatePart::Text(text.clone())], &limits).unwrap();
        let mut frame = Frame::default();
        let template = frame.insert_template(template, &limits).unwrap();
        let render = expression(K::Render {
            template,
            arguments: vec![],
        });
        let mut budget = policy();
        budget.max_value_bytes = 131072;
        budget.max_output_bytes = 131072;
        budget.max_steps = 1_000_000;
        assert_eq!(
            evaluate(&render, Context::Eval, &frame, &limits, &budget)
                .unwrap()
                .value,
            V::Present(Value::Text(text))
        );
        let extra = expression(K::Render {
            template,
            arguments: vec![("extra".parse().unwrap(), E::literal(S::Null))],
        });
        assert!(matches!(
            evaluate(&extra, Context::Eval, &frame, &limits, &budget),
            Err(Err::TemplateArguments)
        ));
    }
}

#[test]
fn evaluator_diagnostics_preserve_limit_categories_and_pointer_causes() {
    use std::error::Error;
    let tight = Limits {
        max_document_bytes: 1,
        ..Limits::default()
    };
    let pointer = htlk_executable::JsonPointer::new("/private-field", &tight).unwrap_err();
    let json = htlk_executable::JsonDocument::new(br#""private-value""#, &tight).unwrap_err();
    let codec = htlk_cbor::encode(&Value::Text("private-value".into()), &tight).unwrap_err();
    let expression = E::literal(S::String("private-value".into()))
        .to_value(&tight)
        .unwrap_err();
    for error in [
        Err::from(pointer),
        Err::from(json),
        Err::from(codec),
        Err::from(expression),
    ] {
        assert_eq!(error.code(), "E_EXPRESSION_LIMIT");
        assert!(error.source().is_some());
        assert!(!error.to_string().contains("private-value"));
    }
    let mut frame = Frame::default();
    bind(&mut frame, "absent", Ok(V::Absent));
    let error = run(&core(C::Length, input("absent")), &frame).unwrap_err();
    assert_eq!(error.code(), "E_EXPRESSION_ABSENT");
}

#[test]
fn scalar_comparison_cartesian_product_matches_native_representation_semantics() {
    let literals = [
        S::Null,
        S::Boolean(false),
        S::Boolean(true),
        S::Integer(-1),
        S::Integer(0),
        S::Integer(1),
        S::Float(FiniteFloat::new(-1.0).unwrap()),
        S::Float(FiniteFloat::new(1.0).unwrap()),
        S::String("".into()),
        S::String("é".into()),
        S::Bytes(vec![]),
        S::Bytes(vec![0, 255]),
    ];
    for left in &literals {
        for right in &literals {
            for op in [B::Eq, B::Ne, B::Lt, B::Le, B::Gt, B::Ge] {
                let result = run(
                    &binary(op, E::literal(left.clone()), E::literal(right.clone())),
                    &Frame::default(),
                );
                if matches!(op, B::Eq | B::Ne)
                    && matches!((left, right), (S::Null, _) | (_, S::Null))
                {
                    let equal = matches!((left, right), (S::Null, S::Null));
                    assert_eq!(
                        result,
                        Ok(V::Present(Value::Bool(if op == B::Eq {
                            equal
                        } else {
                            !equal
                        })))
                    );
                    continue;
                }
                let ordering = match (left, right) {
                    (S::Boolean(a), S::Boolean(b)) if matches!(op, B::Eq | B::Ne) => Some(a.cmp(b)),
                    (S::Integer(a), S::Integer(b)) => Some(a.cmp(b)),
                    (S::Float(a), S::Float(b)) => a.get().partial_cmp(&b.get()),
                    (S::String(a), S::String(b)) => Some(a.cmp(b)),
                    _ => None,
                };
                if let Some(order) = ordering {
                    let expected = match op {
                        B::Eq => order.is_eq(),
                        B::Ne => !order.is_eq(),
                        B::Lt => order.is_lt(),
                        B::Le => !order.is_gt(),
                        B::Gt => order.is_gt(),
                        B::Ge => !order.is_lt(),
                        _ => unreachable!(),
                    };
                    assert_eq!(
                        result,
                        Ok(V::Present(Value::Bool(expected))),
                        "{left:?} {op:?} {right:?}"
                    );
                } else {
                    assert_eq!(result, Err(Err::OperandType), "{left:?} {op:?} {right:?}");
                }
            }
        }
    }
}

#[test]
fn evaluator_preflights_each_zero_budget_and_preserves_wrapped_error_sources() {
    use std::error::Error as _;
    for field in 0..7 {
        let mut p = policy();
        match field {
            0 => p.max_expression_depth = 0,
            1 => p.max_value_bytes = 0,
            2 => p.max_collection_visits = 0,
            3 => p.max_regex_bytes = 0,
            4 => p.max_regex_compiled_bytes = 0,
            5 => p.max_output_bytes = 0,
            _ => p.max_steps = 0,
        };
        assert_eq!(
            evaluate(
                &E::literal(S::Null),
                Context::Eval,
                &Frame::default(),
                &Limits::default(),
                &p
            )
            .unwrap_err(),
            Err::InvalidLimits
        );
    }
    let errors = [
        Err::from(htlk_cbor::decode(&[], &Limits::default()).unwrap_err()),
        Err::from(htlk_executable::ExpressionError::UnknownConstructor),
        Err::from(htlk_executable::TypeError::UnknownPortField),
        Err::from(htlk_analyzer::NativeSchemaError::InvalidSchema),
        Err::from(htlk_analyzer::ExpressionTypeError::TypeMismatch),
        Err::from(htlk_runtime::NativeRegistryError::PolicyNotLinked),
    ];
    for error in errors {
        assert!(error.source().is_some());
        assert!(error.to_string().starts_with(error.code()));
    }
    assert!(Err::OperandType.source().is_none());
}

#[test]
fn lazy_booleans_preserve_pending_error_and_absence() {
    let mut f = Frame::default();
    bind(&mut f, "pending", Ok(V::Pending));
    bind(&mut f, "unavailable", Err(Err::UnavailableSource));
    bind(&mut f, "absent", Ok(V::Absent));
    assert_eq!(
        run(
            &binary(B::And, E::literal(S::Boolean(false)), input("unavailable")),
            &f
        )
        .unwrap(),
        V::Present(Value::Bool(false))
    );
    assert_eq!(
        run(
            &binary(B::Or, E::literal(S::Boolean(true)), input("unavailable")),
            &f
        )
        .unwrap(),
        V::Present(Value::Bool(true))
    );
    assert_eq!(
        run(&binary(B::And, input("pending"), input("unavailable")), &f).unwrap(),
        V::Pending
    );
    assert_eq!(
        run(&core(C::Present, input("unavailable")), &f),
        Err(Err::UnavailableSource)
    );
    assert_eq!(
        run(&core(C::Present, input("absent")), &f).unwrap(),
        V::Present(Value::Bool(false))
    );
    assert_eq!(
        run(&core(C::Present, E::literal(S::Null)), &f).unwrap(),
        V::Present(Value::Bool(true))
    );
    assert_eq!(
        run(&binary(B::Eq, input("absent"), E::literal(S::Null)), &f),
        Err(Err::AbsentOperand)
    );
    assert_eq!(
        run(&expression(K::Not(Box::new(input("pending")))), &f).unwrap(),
        V::Pending
    );
}

#[test]
fn conditions_require_booleans_and_preserve_pending() {
    use htlk_runtime::{ConditionValue, evaluate_condition};
    let mut frame = Frame::default();
    bind(&mut frame, "waiting", Ok(V::Pending));
    assert_eq!(
        evaluate_condition(
            &input("waiting"),
            Context::Preconditions,
            &frame,
            &Limits::default(),
            &policy()
        )
        .unwrap()
        .value,
        ConditionValue::Pending
    );
    assert_eq!(
        evaluate_condition(
            &E::literal(S::Integer(1)),
            Context::Preconditions,
            &frame,
            &Limits::default(),
            &policy()
        )
        .unwrap_err(),
        Err::OperandType
    );
    assert_eq!(
        evaluate_condition(
            &E::literal(S::Boolean(false)),
            Context::Preconditions,
            &frame,
            &Limits::default(),
            &policy()
        )
        .unwrap()
        .value,
        ConditionValue::Ready(false)
    );
}

#[test]
fn scalar_comparisons_do_not_coerce_and_length_counts_unicode_scalars() {
    let f = Frame::default();
    assert_eq!(
        run(
            &binary(
                B::Eq,
                E::literal(S::Integer(1)),
                E::literal(S::Float(FiniteFloat::new(1.0).unwrap()))
            ),
            &f
        ),
        Err(Err::OperandType)
    );
    assert_eq!(
        run(
            &binary(
                B::Lt,
                E::literal(S::Boolean(false)),
                E::literal(S::Boolean(true))
            ),
            &f
        ),
        Err(Err::OperandType)
    );
    assert_eq!(
        run(
            &binary(
                B::Eq,
                E::literal(S::Bytes(vec![1])),
                E::literal(S::Bytes(vec![1]))
            ),
            &f
        ),
        Err(Err::OperandType)
    );
    assert_eq!(
        run(
            &binary(B::Ne, E::literal(S::Null), expression(K::List(vec![]))),
            &f
        )
        .unwrap(),
        V::Present(Value::Bool(true))
    );
    assert_eq!(
        run(&core(C::Length, E::literal(S::String("é😀".into()))), &f).unwrap(),
        V::Present(Value::Integer(2))
    );
    assert_eq!(
        run(&core(C::Length, E::literal(S::Bytes(vec![1, 2, 3]))), &f).unwrap(),
        V::Present(Value::Integer(3))
    );
}

#[test]
fn collections_preserve_null_omit_absence_and_reject_absent_list_elements() {
    let mut f = Frame::default();
    bind(&mut f, "missing", Ok(V::Absent));
    let record = expression(K::Record(vec![
        ("optional".into(), input("missing")),
        ("null".into(), E::literal(S::Null)),
    ]));
    assert_eq!(
        run(&record, &f).unwrap(),
        V::Present(Value::Map(
            Map::try_from_entries([("null".into(), Value::Null)]).unwrap()
        ))
    );
    let get = expression(K::Get {
        value: Box::new(record),
        path: vec![PathStep::Field("optional".into())],
    });
    assert_eq!(run(&get, &f).unwrap(), V::Absent);
    assert_eq!(
        run(&expression(K::List(vec![input("missing")])), &f),
        Err(Err::AbsentOperand)
    );
    let get = expression(K::Get {
        value: Box::new(expression(K::List(vec![E::literal(S::Integer(7))]))),
        path: vec![PathStep::Index(0)],
    });
    assert_eq!(run(&get, &f).unwrap(), V::Present(Value::Integer(7)));
}

#[test]
fn reference_paths_support_explicit_optional_bindings_and_strict_fallback() {
    let mut f = Frame::default();
    bind(
        &mut f,
        "record",
        Ok(V::Present(Value::Map(
            Map::try_from_entries([("known".into(), Value::Integer(4))]).unwrap(),
        ))),
    );
    let projected = |name: &str| {
        expression(K::Ref {
            source: R::Input("record".parse().unwrap()),
            path: vec![PathStep::Field(name.into())],
        })
    };
    assert_eq!(
        run(&projected("known"), &f).unwrap(),
        V::Present(Value::Integer(4))
    );
    assert_eq!(run(&projected("optional"), &f), Err(Err::InvalidProjection));
    f.bind(
        R::Input("record".parse().unwrap()),
        vec![PathStep::Field("optional".into())],
        Ok(V::Absent),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(run(&projected("optional"), &f).unwrap(), V::Absent);
}

#[test]
fn outcomes_and_prompt_rendering_are_native_and_ordered() {
    let mut f = Frame::default();
    let node: Identifier = "worker".parse().unwrap();
    f.set_outcome(node.clone(), Outcome::Pending, &Limits::default())
        .unwrap();
    assert_eq!(
        run(&expression(K::Status(node.clone())), &f).unwrap(),
        V::Pending
    );
    f.set_outcome(
        node.clone(),
        Outcome::Failed {
            code: "E_TEST".into(),
            message: "redacted".into(),
        },
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(
        run(&expression(K::Status(node.clone())), &f).unwrap(),
        V::Present(Value::Text("failed".into()))
    );
    let error_code = expression(K::Get {
        value: Box::new(expression(K::Error(node))),
        path: vec![PathStep::Field("code".into())],
    });
    assert_eq!(
        run(&error_code, &f).unwrap(),
        V::Present(Value::Text("E_TEST".into()))
    );
    let template = PromptTemplate::new(
        vec![(
            "n".parse().unwrap(),
            Port::new(ValueType::builtin(P::Integer), true),
        )],
        vec![
            TemplatePart::Text("n=".into()),
            TemplatePart::Slot("n".parse().unwrap()),
            TemplatePart::Text("!".into()),
        ],
        &Limits::default(),
    )
    .unwrap();
    let template = f.insert_template(template, &Limits::default()).unwrap();
    let render = expression(K::Render {
        template,
        arguments: vec![("n".parse().unwrap(), E::literal(S::Integer(42)))],
    });
    assert_eq!(
        run(&render, &f).unwrap(),
        V::Present(Value::Text("n=42!".into()))
    );
}

struct Functions(Frame);

#[test]
fn float_templates_use_ecmascript_text_with_checked_execution_and_exact_budgets() {
    use htlk_analyzer::ExpressionTypeEnvironment;
    use htlk_runtime::CheckedExpression;
    let codec = Limits::default();
    let template = PromptTemplate::new(
        vec![(
            "x".parse().unwrap(),
            Port::new(ValueType::builtin(P::Float), false),
        )],
        vec![
            TemplatePart::Text("{x}=".into()),
            TemplatePart::Slot("x".parse().unwrap()),
            TemplatePart::Text(" / ".into()),
            TemplatePart::Slot("x".parse().unwrap()),
        ],
        &codec,
    )
    .unwrap();
    let mut frame = Frame::default();
    let id = frame.insert_template(template.clone(), &codec).unwrap();
    let render = expression(K::Render {
        template: id,
        arguments: vec![("x".parse().unwrap(), input("x"))],
    });
    let mut env = ExpressionTypeEnvironment::default();
    env.templates.insert(id, template);
    env.references.insert(
        R::Input("x".parse().unwrap()),
        Port::new(ValueType::builtin(P::Float), true),
    );
    let checked = CheckedExpression::new(&render, Context::Eval, &env, None, &codec).unwrap();
    for (number, text) in [
        (0.75, "0.75"),
        (1.0, "1"),
        (0.0, "0"),
        (-0.0, "0"),
        (-12.5, "-12.5"),
        (12.5, "12.5"),
        (1e-7, "1e-7"),
        (1e-6, "0.000001"),
        (1e-5, "0.00001"),
        (1e20, "100000000000000000000"),
        (1e21, "1e+21"),
        (1e22, "1e+22"),
        (f64::from_bits(1), "5e-324"),
        (f64::MAX, "1.7976931348623157e+308"),
        (9007199254740992.0, "9007199254740992"),
    ] {
        bind(
            &mut frame,
            "x",
            Ok(V::Present(Value::Float(FiniteFloat::new(number).unwrap()))),
        );
        let expected = V::Present(Value::Text(format!("{{x}}={text} / {text}")));
        let result = checked.evaluate(&frame, None, &policy()).unwrap();
        assert_eq!(result.value, expected);
        assert_eq!(run(&render, &frame).unwrap(), expected);
        let V::Present(value) = &expected else {
            unreachable!()
        };
        let size = htlk_cbor::encode(value, &codec).unwrap().len() as u64;
        let mut exact = policy();
        exact.max_output_bytes = size;
        exact.max_steps = result.usage.steps;
        assert_eq!(checked.evaluate(&frame, None, &exact).unwrap(), result);
        exact.max_output_bytes -= 1;
        assert!(matches!(
            checked.evaluate(&frame, None, &exact),
            Err(Err::Limit("output bytes"))
        ));
        exact.max_output_bytes = size;
        exact.max_steps -= 1;
        assert!(matches!(
            checked.evaluate(&frame, None, &exact),
            Err(Err::Limit(_))
        ));
    }
    for value in [
        Value::Integer(1),
        Value::Text("1".into()),
        Value::Bool(true),
        Value::Null,
    ] {
        bind(&mut frame, "x", Ok(V::Present(value)));
        assert_eq!(run(&render, &frame), Err(Err::OperandType));
        assert_eq!(
            checked.evaluate(&frame, None, &policy()),
            Err(Err::OperandType)
        );
    }
    bind(&mut frame, "x", Ok(V::Pending));
    assert_eq!(run(&render, &frame).unwrap(), V::Pending);
    assert_eq!(
        checked.evaluate(&frame, None, &policy()).unwrap().value,
        V::Pending
    );
    bind(&mut frame, "x", Ok(V::Absent));
    assert_eq!(run(&render, &frame), Err(Err::AbsentOperand));
    assert_eq!(
        checked.evaluate(&frame, None, &policy()),
        Err(Err::AbsentOperand)
    );
}

impl EvaluationContext for Functions {
    fn resolve(&self, r: &R, p: &[PathStep], m: &mut EvaluationMeter<'_>) -> Result<V, Err> {
        self.0.resolve(r, p, m)
    }

    fn outcome(&self, n: &Identifier) -> Option<&Outcome> {
        self.0.outcome(n)
    }

    fn template(&self, d: &Digest) -> Option<&PromptTemplate> {
        self.0.template(d)
    }

    fn call(
        &self,
        _: Digest,
        name: &Identifier,
        args: &[A],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Err> {
        meter.charge(10)?;
        match (name.as_str(), args) {
            ("optional", [A::Value(V::Absent)]) => Ok(V::Present(Value::Bool(true))),
            ("callback", [A::Function { name, .. }]) => {
                Ok(V::Present(Value::Text(name.as_str().to_owned())))
            },
            ("pending", []) => Ok(V::Pending),
            _ => Err(Err::UnknownFunction),
        }
    }
}

#[test]
fn native_function_arguments_keep_optional_and_callable_metadata_separate() {
    let d = Digest::from_bytes([1; 32]);
    let mut f = Frame::default();
    bind(&mut f, "optional", Ok(V::Absent));
    bind(&mut f, "pending", Ok(V::Pending));
    let f = Functions(f);
    let call = |name: &str, args| {
        expression(K::Call {
            function: F::Library {
                library: d,
                name: name.parse().unwrap(),
            },
            arguments: args,
        })
    };
    assert_eq!(
        run(&call("optional", vec![input("optional")]), &f).unwrap(),
        V::Present(Value::Bool(true))
    );
    let callback = expression(K::FunctionRef {
        library: d,
        name: "selected".parse().unwrap(),
    });
    assert_eq!(run(&callback, &f), Err(Err::CallableAsValue));
    assert_eq!(
        run(&call("callback", vec![callback]), &f).unwrap(),
        V::Present(Value::Text("selected".into()))
    );
    assert_eq!(
        run(&call("callback", vec![input("pending")]), &f),
        Ok(V::Pending)
    );
    assert_eq!(run(&call("pending", vec![]), &f), Err(Err::OperandType));
    let callback = expression(K::FunctionRef {
        library: d,
        name: "selected".parse().unwrap(),
    });
    let mut tight = policy();
    tight.max_expression_depth = 1;
    assert!(matches!(
        evaluate(
            &call("callback", vec![callback]),
            Context::Eval,
            &f,
            &Limits::default(),
            &tight
        ),
        Err(Err::Limit("expression depth"))
    ));
}

#[test]
fn policy_limits_are_fresh_and_small_outputs_can_read_larger_inputs() {
    let f = Frame::default();
    let e = E::literal(S::Boolean(true));
    let mut limits = policy();
    limits.max_steps = 2;
    limits.max_output_bytes = 1;
    let a = evaluate(&e, Context::Eval, &f, &Limits::default(), &limits).unwrap();
    assert_eq!(a.usage.steps, 2);
    assert_eq!(
        evaluate(&e, Context::Eval, &f, &Limits::default(), &limits).unwrap(),
        a
    );
    limits.max_steps = 1;
    assert_eq!(
        evaluate(&e, Context::Eval, &f, &Limits::default(), &limits)
            .unwrap_err()
            .code(),
        "E_EXPRESSION_LIMIT"
    );
    let e = binary(
        B::Gt,
        core(C::Length, E::literal(S::String("long input".into()))),
        E::literal(S::Integer(0)),
    );
    let mut limits = policy();
    limits.max_output_bytes = 1;
    assert_eq!(
        evaluate(&e, Context::Eval, &f, &Limits::default(), &limits)
            .unwrap()
            .value,
        V::Present(Value::Bool(true))
    );
    limits.max_value_bytes = 1;
    assert_eq!(
        evaluate(&e, Context::Eval, &f, &Limits::default(), &limits)
            .unwrap_err()
            .code(),
        "E_EXPRESSION_LIMIT"
    );
    let e = expression(K::Regex {
        pattern: "[a-z]+".into(),
        flags: "i".into(),
    });
    let result = run(&e, &f).unwrap();
    assert!(matches!(result, V::Present(Value::Map(_))));
    let mut limits = policy();
    limits.max_regex_bytes = 1;
    assert_eq!(
        evaluate(&e, Context::Eval, &f, &Limits::default(), &limits)
            .unwrap_err()
            .code(),
        "E_EXPRESSION_LIMIT"
    );
}

fn exercise_depth() {
    let codec = Limits {
        max_depth: 128,
        ..Limits::default()
    };
    let mut bytes = b"\x82\x63not".repeat(126);
    bytes.extend_from_slice(b"\x82\x67literal\xf5");
    let expr = E::decode(&bytes, &codec).unwrap();
    assert_eq!(
        evaluate(&expr, Context::Eval, &Frame::default(), &codec, &policy())
            .unwrap()
            .value,
        V::Present(Value::Bool(true))
    );
    let mut limits = policy();
    limits.max_expression_depth = 126;
    assert_eq!(
        evaluate(&expr, Context::Eval, &Frame::default(), &codec, &limits)
            .unwrap_err()
            .code(),
        "E_EXPRESSION_LIMIT"
    );
}

#[test]
fn evaluator_depth_on_controlled_stacks() {
    const CHILD: &str = "HTLK_EVALUATOR_STACK";
    if let Ok(size) = std::env::var(CHILD) {
        std::thread::Builder::new()
            .stack_size(size.parse().unwrap())
            .spawn(exercise_depth)
            .unwrap()
            .join()
            .unwrap();
        return;
    }
    for size in [512 * 1024, 2 * 1024 * 1024] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "evaluator_depth_on_controlled_stacks",
                "--nocapture",
            ])
            .env(CHILD, size.to_string())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stack {size}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
