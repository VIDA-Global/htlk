//! Canonical single-scope documents for analyzer contracts.
use htlk_executable::*;
use htlk_executable::{cbor::Limits, digest::Digest};

pub(super) fn document(scope: ScopeFields) -> CanonicalDocument {
    let l = Limits::default();
    let policy = PolicyDocument::new(
        PolicyFields {
            cost_unit: "credits".into(),
            defaults: ExecutionLimits::new()
                .with_timeout_ms(1000)
                .unwrap()
                .with_attempt_timeout_ms(100)
                .unwrap()
                .with_max_concurrency(1)
                .unwrap(),
            evaluator_limits: EvaluatorLimits {
                max_expression_depth: 64,
                max_value_bytes: 65536,
                max_collection_visits: 10000,
                max_regex_bytes: 4,
                max_regex_compiled_bytes: 4096,
                max_output_bytes: 65536,
                max_steps: 100000,
            },
            maximum_scope_depth: 32,
            maximum_expanded_nodes: 1000,
        },
        &l,
    )
    .unwrap();
    let id = Digest::from_bytes([1; 32]);
    let engine = EngineIdentity::new("test".into(), "1".into(), "1".into(), id, &l).unwrap();
    let profile = ExecutionProfile::new(
        id,
        engine.clone(),
        engine.clone(),
        engine,
        policy.digest(),
        &l,
    )
    .unwrap();
    let scope = Scope::new(scope, &l).unwrap();
    let mut f = DocumentFields::new("test.analysis".into(), profile, scope.digest(&l).unwrap());
    f.scopes.insert(f.root_scope, scope);
    f.documents
        .insert(policy.digest(), policy.document().clone());
    CanonicalDocument::new(f, &l).unwrap()
}

pub(super) fn ports(name: &str, builtin: BuiltinType) -> PortTable {
    PortTable::new(
        vec![(
            name.parse().unwrap(),
            Port::new(ValueType::builtin(builtin), true),
        )],
        &Limits::default(),
    )
    .unwrap()
}

pub(super) fn conditional_scope(complement: bool) -> ScopeFields {
    let l = Limits::default();
    let condition = Expression::new(
        ExpressionKind::Ref {
            source: ValueReference::Input("flag".parse().unwrap()),
            path: vec![],
        },
        &l,
    )
    .unwrap();
    let second = if complement {
        Expression::new(ExpressionKind::Not(Box::new(condition.clone())), &l).unwrap()
    } else {
        condition.clone()
    };
    ScopeFields {
        inputs: ports("flag", BuiltinType::Boolean),
        outputs: ports("result", BuiltinType::Boolean),
        edges: vec![
            Edge::new(
                "a".parse().unwrap(),
                EdgeSource::Input("flag".parse().unwrap()),
                EdgeDestination::Output("result".parse().unwrap()),
            )
            .with_guard(condition),
            Edge::new(
                "b".parse().unwrap(),
                EdgeSource::Input("flag".parse().unwrap()),
                EdgeDestination::Output("result".parse().unwrap()),
            )
            .with_guard(second),
        ],
        ..Default::default()
    }
}
