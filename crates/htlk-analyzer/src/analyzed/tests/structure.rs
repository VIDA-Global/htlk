use super::*;
use crate::{LinkedDocument, StructuralLimit, structure::analyze};

fn shared_body(iterations: u64) -> DocumentFields {
    let limits = &Limits::default();
    let node = |name: &str, operation| {
        let mut fields = NodeFields::new(name.parse().unwrap(), operation);
        fields.guard = Expression::literal(ScalarLiteral::Boolean(false));
        if matches!(fields.operation, Operation::Eval(_)) {
            fields.outputs = ports("value", BuiltinType::Boolean);
        }
        Node::new(fields, limits).unwrap()
    };
    let scope = |nodes| {
        Scope::new(
            ScopeFields {
                nodes,
                ..Default::default()
            },
            limits,
        )
        .unwrap()
    };
    let eval = || Operation::Eval(Expression::literal(ScalarLiteral::Boolean(true)));
    let leaf = scope(vec![node("a", eval()), node("b", eval())]);
    let body = leaf.digest(limits).unwrap();
    let repeat = |max_iterations| Operation::Loop {
        body,
        max_iterations,
        initializers: vec![],
        until: Expression::literal(ScalarLiteral::Boolean(true)),
    };
    let nested = scope(vec![
        node("long", repeat(iterations)),
        node("short", repeat(2)),
    ]);
    let middle = nested.digest(limits).unwrap();
    let mut fields = document(ScopeFields {
        nodes: vec![
            node("direct", Operation::Scope(body)),
            node("nested", Operation::Scope(middle)),
        ],
        ..Default::default()
    })
    .fields()
    .clone();
    fields.scopes.extend([(middle, nested), (body, leaf)]);
    fields
}

#[test]
fn diamond_counts_every_use_even_under_false_guards_and_immediate_termination() {
    let fields = shared_body(5);
    let linked = LinkedDocument::new(fields.clone(), &Limits::default()).unwrap();
    let mut policy = linked.policy().fields().clone();
    // Two root wrappers, two loop wrappers and eight executions of both leaves.
    policy.maximum_expanded_nodes = 20;
    policy.maximum_scope_depth = 3;
    let summary = analyze(&fields, &policy).unwrap();
    assert_eq!(summary, linked.structural_summary());
    assert_eq!((summary.scope_depth(), summary.expanded_nodes()), (3, 20));
    for (depth, nodes, limit, maximum) in [
        (2, 20, StructuralLimit::ScopeDepth, 2),
        (3, 19, StructuralLimit::ExpandedNodes, 19),
        (3, 1, StructuralLimit::ExpandedNodes, 1),
    ] {
        policy.maximum_scope_depth = depth;
        policy.maximum_expanded_nodes = nodes;
        assert_eq!(
            analyze(&fields, &policy),
            Err(crate::LinkageError::StructuralLimitExceeded { limit, maximum })
        );
    }
    policy.maximum_expanded_nodes = u64::MAX;
    assert_eq!(
        analyze(&shared_body(i64::MAX as u64), &policy),
        Err(crate::LinkageError::StructuralLimitExceeded {
            limit: StructuralLimit::ExpandedNodes,
            maximum: u64::MAX
        })
    );
}
