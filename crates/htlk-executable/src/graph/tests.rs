use super::*;
use crate::{BuiltinType, ExpressionKind, ValueType};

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
