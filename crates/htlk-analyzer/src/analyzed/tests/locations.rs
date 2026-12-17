use super::*;

fn evaluation(name: &str) -> NodeFields {
    let mut node = NodeFields::new(
        name.parse().unwrap(),
        Operation::Eval(Expression::literal(ScalarLiteral::Boolean(true))),
    );
    node.outputs = ports("value", BuiltinType::Boolean);
    node
}

#[test]
fn nested_contract_errors_resolve_the_authored_field_of_the_second_node() {
    let limits = Limits::default();
    let first = Node::new(evaluation("first"), &limits).unwrap();
    let bad = Expression::new(
        ExpressionKind::Not(Box::new(Expression::literal(ScalarLiteral::Integer(1)))),
        &limits,
    )
    .unwrap();
    for name in ["guard", "preconditions", "postconditions", "operation/1"] {
        let mut second = evaluation("second");
        match name {
            "guard" => second.guard = bad.clone(),
            "preconditions" => second.preconditions = bad.clone(),
            "postconditions" => second.postconditions = bad.clone(),
            _ => second.operation = Operation::Eval(bad.clone()),
        }
        let scope = ScopeFields {
            nodes: vec![first.clone(), Node::new(second, &limits).unwrap()],
            ..Default::default()
        };
        assert_report(scope, "C_TYPE", &format!("/nodes/1/{name}/1"));
    }
}

#[test]
fn conflicting_writers_name_the_destination_and_only_its_incoming_edges() {
    let limits = Limits::default();
    let output = |name: &str| {
        (
            name.parse().unwrap(),
            Port::new(ValueType::builtin(BuiltinType::Boolean), true),
        )
    };
    let edge = |id: &str, port: &str| {
        Edge::new(
            id.parse().unwrap(),
            EdgeSource::Input("flag".parse().unwrap()),
            EdgeDestination::Output(port.parse().unwrap()),
        )
    };
    let source = document(ScopeFields {
        inputs: ports("flag", BuiltinType::Boolean),
        outputs: PortTable::new(vec![output("result"), output("other")], &limits).unwrap(),
        edges: vec![edge("a", "result"), edge("b", "other"), edge("c", "result")],
        ..Default::default()
    });
    let error = analyze_document(source.clone(), NativeSchemaOptions::default(), &limits)
        .err()
        .unwrap();
    let report = error.diagnostic(&source, &limits).unwrap();
    let base = format!("/scopes/{}", source.fields().root_scope);
    assert_eq!(report.code, "C_BINDING");
    assert_eq!(
        report.location.pointer.to_string(),
        format!("{base}/outputs/result")
    );
    let writers: Vec<_> = report
        .related_locations
        .iter()
        .map(|l| l.pointer.to_string())
        .collect();
    assert_eq!(writers, [0, 2].map(|n| format!("{base}/edges/{n}")));
    let graph = error
        .source()
        .unwrap()
        .downcast_ref::<crate::GraphVerificationError>()
        .unwrap();
    let budget = writers
        .iter()
        .map(|p| p.len() + size_of::<crate::AnalysisLocation>())
        .sum::<usize>();
    for maximum in [budget - 1, budget] {
        let bounded = Limits {
            max_document_bytes: maximum,
            ..limits
        };
        let locations = crate::diagnostic::graph_location(&source, graph, &bounded);
        if maximum == budget {
            assert_eq!(locations.unwrap().1, report.related_locations);
        } else {
            assert!(
                matches!(locations,Err(crate::LinkageError::LimitExceeded{maximum:m,..}) if m==maximum)
            );
        }
    }
}

#[test]
fn missing_next_value_names_the_carried_declaration_not_the_public_output() {
    let limits = Limits::default();
    let source = document(ScopeFields {
        carried: ports("state", BuiltinType::Boolean),
        outputs: ports("state", BuiltinType::Boolean),
        ..Default::default()
    });
    let root = source.fields().root_scope;
    let kind = crate::ScopeVerificationErrorKind::MissingCandidate(crate::WaitVertex::Next(
        "state".parse().unwrap(),
    ));
    let error = crate::DocumentAnalysisError::from(crate::GraphVerificationError {
        scope_use: Some(ScopeUse::Node {
            scope: digest::Digest::from_bytes([3; 32]),
            node: "loop_node".parse().unwrap(),
        }),
        scope: Some(root),
        cause: Box::new(crate::ScopeVerificationError {
            site: None,
            expression_path: None,
            kind,
        }),
    });
    let report = error.diagnostic(&source, &limits).unwrap();
    assert_eq!(report.code, "C_BINDING");
    assert_eq!(
        report.location.pointer.to_string(),
        format!("/scopes/{root}/carried/state")
    );
    report
        .location
        .pointer
        .resolve_value(&source.to_value(&limits).unwrap())
        .unwrap();
}
