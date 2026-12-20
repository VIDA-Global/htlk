use super::*;
use crate::{BuiltinType, ExpressionKind, ValueType};

use InspectionQuery as Q;

const QUERIES: &[(&str, Q, &str, &str)] = &[
    ("open_caller", Q::OpenCaller, "", "at"),
    ("open_snapshot", Q::OpenSnapshot, "run_id", "at"),
    ("refresh_snapshot", Q::RefreshSnapshot, "snapshot", ""),
    (
        "list_runs",
        Q::ListRuns,
        "",
        "cursor fingerprint page_size run_id since_ms status until_ms",
    ),
    ("select", Q::Select, "entity snapshot", ""),
    ("inspect_entity", Q::InspectEntity, "reference snapshot", ""),
    ("resolve_reference", Q::ResolveReference, "reference", ""),
    (
        "list_entities",
        Q::ListEntities,
        "kind snapshot",
        "cursor page_size",
    ),
    (
        "read_history",
        Q::ReadHistory,
        "snapshot",
        "cursor page_size reference",
    ),
    (
        "read_changes",
        Q::ReadChanges,
        "",
        "after page_size through",
    ),
    (
        "follow_relations",
        Q::FollowRelations,
        "reference relation snapshot",
        "cursor page_size",
    ),
    (
        "read_content",
        Q::ReadContent,
        "kind max_bytes reference snapshot",
        "",
    ),
    (
        "read_original_artifact",
        Q::ReadOriginalArtifact,
        "max_bytes reference snapshot",
        "",
    ),
];

#[test]
fn decoded_artifacts_require_an_explicit_optional_payload_field() {
    let l = Limits::default();
    let mut fields = NodeFields::new("read".parse().unwrap(), Operation::Inspect(Q::ReadArtifact));
    (fields.inputs, fields.outputs) =
        Q::artifact_ports(ValueType::builtin(BuiltinType::Integer), &l).unwrap();
    let node = Node::new(fields.clone(), &l).unwrap();
    assert_eq!(Node::decode(&node.encode(&l).unwrap(), &l).unwrap(), node);
    fields.outputs = Q::OpenCaller.ports(&l).unwrap().1;
    assert!(Node::new(fields.clone(), &l).is_err());
    fields.outputs = PortTable::default();
    assert!(Node::new(fields, &l).is_err());
    assert!(matches!(
        Q::ReadArtifact.ports(&l),
        Err(GraphRecordError::InvalidPorts(_))
    ));
}

#[test]
fn inspection_wire_contracts_distinguish_selector_presence_and_pagination_domains() {
    let l = Limits::default();
    for &(name, query, required, optional) in QUERIES {
        let op = Operation::Inspect(query);
        let wire = Value::Array(vec![
            Value::Text("inspect".into()),
            Value::Text(name.into()),
        ]);
        assert_eq!(Operation::from_value(&wire, &l).unwrap(), op);
        assert_eq!(op.to_value(&l).unwrap(), wire);
        let (inputs, outputs) = query.ports(&l).unwrap();
        assert_eq!(outputs.len(), 1);
        assert!(outputs.get("value").unwrap().required());
        for (names, presence) in [(required, true), (optional, false)] {
            for port in names.split_whitespace() {
                assert_eq!(
                    inputs.get(port).unwrap().required(),
                    presence,
                    "{name}.{port}"
                );
            }
        }
        assert_eq!(
            inputs.len(),
            required.split_whitespace().count() + optional.split_whitespace().count()
        );
        let mut fields = NodeFields::new("read".parse().unwrap(), op);
        fields.outputs = outputs;
        assert!(Node::new(fields.clone(), &l).is_err());
        fields.inputs = inputs;
        let node = Node::new(fields, &l).unwrap();
        assert_eq!(Node::decode(&node.encode(&l).unwrap(), &l).unwrap(), node);
    }
}

fn check(build: impl Fn(&Limits) -> Result<Value, GraphRecordError>) {
    let limits = Limits::default();
    let wire = build(&limits).unwrap();
    let depth = (1..=limits.max_depth)
        .find(|depth| {
            htlk_cbor::encode(
                &wire,
                &Limits {
                    max_depth: *depth,
                    ..limits
                },
            )
            .is_ok()
        })
        .unwrap();
    let exact = Limits {
        max_document_bytes: htlk_cbor::encode(&wire, &limits).unwrap().len(),
        max_depth: depth,
    };
    assert_eq!(build(&exact).unwrap(), wire);
    for short in [
        Limits {
            max_depth: depth - 1,
            ..exact
        },
        Limits {
            max_document_bytes: exact.max_document_bytes - 1,
            ..exact
        },
    ] {
        assert!(htlk_cbor::encode(&wire, &short).is_err());
        assert!(build(&short).is_err());
    }
}

#[test]
fn checked_graph_builders_agree_with_the_codec_at_each_embedding_boundary() {
    let limits = &Limits::default();
    let mut guard = Expression::literal(ScalarLiteral::Boolean(true));
    for _ in 0..4 {
        guard = Expression::new(ExpressionKind::Not(Box::new(guard)), limits).unwrap();
    }
    let edge = Edge::new(
        "publish".parse().unwrap(),
        EdgeSource::Output {
            node: "worker".parse().unwrap(),
            port: "value".parse().unwrap(),
        },
        EdgeDestination::Output("result".parse().unwrap()),
    )
    .with_guard(guard.clone());
    check(|l| edge.to_value(l));
    let eval = Operation::Eval(guard);
    check(|l| eval.to_value(l));
    let mcp = Operation::Mcp {
        binding: Digest::from_bytes([9; 32]),
        retry: RetryPolicy::new(2, vec!["MCP_TIMEOUT".into()], vec![1], limits).unwrap(),
    };
    check(|l| mcp.to_value(l));
    let mut fields = NodeFields::new("worker".parse().unwrap(), eval);
    assert!(matches!(
        Node::new(fields.clone(), limits),
        Err(GraphRecordError::InvalidPorts(_))
    ));
    fields.outputs = PortTable::new(
        vec![(
            "value".parse().unwrap(),
            Port::new(ValueType::builtin(BuiltinType::Boolean), true),
        )],
        limits,
    )
    .unwrap();
    let node = Node::new(fields, limits).unwrap();
    check(|l| node.to_value(l));
    let scope = Scope::new(
        ScopeFields {
            nodes: vec![node],
            edges: vec![edge],
            ..Default::default()
        },
        limits,
    )
    .unwrap();
    check(|l| scope.to_value(l));
}
