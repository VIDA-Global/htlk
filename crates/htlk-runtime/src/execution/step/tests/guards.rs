use super::*;

#[test]
fn only_a_true_guard_requires_exact_ports_and_ordered_nonempty_edge_failures() {
    actix::System::new().block_on(check_guard_admission());
}

async fn check_guard_admission() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let limits = &runtime.config.limits;
    let invocation = InvocationId::new(scope.id, &"review".parse().unwrap(), limits).unwrap();
    let inputs = ports("answer", BuiltinType::Boolean);
    let guard = SecurityLabels::new(vec!["guard".into()], limits).unwrap();
    let selected = SecurityLabels::new(vec!["selected".into()], limits).unwrap();
    let cause = crate::failure::FailureCause {
        invocation,
        code: FailureCode::Policy,
        location: None,
    };
    let reduce = |active, port: &str, edges: &[&str]| {
        let failures = edges
            .iter()
            .map(|edge| binding::BindingFailure {
                edge: edge.parse().unwrap(),
                error: RuntimeFailure::new(FailureCode::Dependency),
                source_error: Some(RuntimeFailure::new(FailureCode::Policy)),
                causes: vec![cause.clone()],
            })
            .collect();
        let decision = BindingDecision::Failed {
            failures,
            influence: selected.clone(),
        };
        binding::reduce_admission(
            GuardEvaluation {
                state: GuardState::Value(active),
                influence: guard.clone(),
                causes: vec![],
            },
            &inputs,
            &BTreeMap::from([(port.parse().unwrap(), decision)]),
            limits,
        )
    };
    for (port, edges) in [
        ("other", vec!["a"]),
        ("answer", vec![]),
        ("answer", vec!["a", "a"]),
        ("answer", vec!["b", "a"]),
    ] {
        assert_eq!(
            reduce(false, port, &edges).unwrap(),
            AdmissionDecision::GuardSkipped(guard.clone())
        );
        assert!(matches!(
            reduce(true, port, &edges),
            Err(binding::ReducerError::InvalidPlan)
        ));
    }
    let AdmissionDecision::InputsFailed {
        failures,
        influence,
    } = reduce(true, "answer", &["a", "b"]).unwrap()
    else {
        panic!()
    };
    assert_eq!(influence.as_slice(), ["guard", "selected"]);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].port.as_str(), "answer");
    assert_eq!(failures[0].failures.len(), 2);
    assert_eq!(failures[0].failures[1].causes, [cause]);
}

#[test]
fn stored_guard_causes_distinguish_legacy_omission_from_unreadable_locations() {
    actix::System::new().block_on(check_stored_causes());
}

async fn check_stored_causes() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let review = "review".parse::<Identifier>().unwrap();
    let invocation = scope.nodes[&review].key.id.clone();
    let cause = object([
        ("invocation_id", Value::Text(invocation.clone())),
        ("code", Value::Text("E_POLICY".into())),
        ("location", Value::Text("/a~1b/~0".into())),
    ])
    .unwrap();
    let baseline = object([
        ("value", Value::Bool(false)),
        ("influence_labels", Value::Array(vec![])),
    ])
    .unwrap();
    let bad = replace(&cause, [("location", Value::Integer(42))]).unwrap();
    let cases = [
        None,
        Some(Value::Array(vec![cause])),
        Some(Value::Null),
        Some(Value::Array(vec![bad])),
        Some(Value::Array(vec![Value::Null])),
    ];
    for (i, causes) in cases.into_iter().enumerate() {
        let id = format!("stored-guard:{i}");
        let payload = match causes {
            None => baseline.clone(),
            Some(value) => replace(&baseline, [("causes", value)]).unwrap(),
        };
        let write = insert(RecordFamily::Guard, &id, payload, true);
        commit(&runtime, &lease, id.clone(), vec![write], None)
            .await
            .unwrap();
        let site = ExpressionSite::NodeGuard(review.clone());
        let result = guard(&runtime, &lease, &scope, site, id).await;
        if i >= 2 {
            assert_eq!(result.err().unwrap().code(), FailureCode::Invariant);
            continue;
        }
        let (guard, write) = result.unwrap();
        assert!(write.is_none());
        assert!(matches!(guard.state, GuardState::Value(false)));
        assert_eq!(guard.causes.len(), i);
        if let Some(cause) = guard.causes.first() {
            assert_eq!(cause.invocation.to_string(), invocation);
            assert_eq!(cause.code, FailureCode::Policy);
            assert_eq!(cause.location.as_ref().unwrap().to_string(), "/a~1b/~0");
        }
    }
}
