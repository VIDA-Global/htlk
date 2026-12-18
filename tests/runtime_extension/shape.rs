use htlk_executable::{
    CanonicalDocument, ExecutionLimits, Expression, Node, ScalarLiteral, Scope, cbor::Limits,
};

pub(super) fn variants(
    document: &CanonicalDocument,
) -> impl Iterator<Item = (&'static str, CanonicalDocument)> {
    [
        "wrapper-pre",
        "wrapper-post",
        "wrapper-limit",
        "node-guard",
        "node-pre",
        "node-post",
        "node-limit",
        "edge-guard",
    ]
    .into_iter()
    .map(move |case| {
        let limits = Limits::default();
        let mut fields = document.fields().clone();
        let mut root = fields
            .scopes
            .remove(&fields.root_scope)
            .unwrap()
            .fields()
            .clone();
        let condition = Expression::literal(ScalarLiteral::Boolean(false));
        let budget = ExecutionLimits::new().with_timeout_ms(1000).unwrap();
        match case {
            "wrapper-pre" => root.preconditions = condition,
            "wrapper-post" => root.postconditions = condition,
            "wrapper-limit" => root.limits = budget,
            "edge-guard" => root.edges[0] = root.edges[0].clone().with_guard(condition),
            _ => {
                let mut node = root.nodes[0].fields().clone();
                match case {
                    "node-guard" => node.guard = condition,
                    "node-pre" => node.preconditions = condition,
                    "node-post" => node.postconditions = condition,
                    "node-limit" => node.limits = budget,
                    _ => unreachable!(),
                }
                root.nodes[0] = Node::new(node, &limits).unwrap();
            },
        }
        let root = Scope::new(root, &limits).unwrap();
        fields.root_scope = root.digest(&limits).unwrap();
        fields.scopes.insert(fields.root_scope, root);
        (case, CanonicalDocument::new(fields, &limits).unwrap())
    })
}
