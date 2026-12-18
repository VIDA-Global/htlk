use super::*;
use crate::support;
use htlk_executable::{BinaryOperator, CanonicalDocument, Node};

#[test]
fn reused_plans_charge_both_named_sites_but_only_one_child_plan() {
    let limits = &Limits::default();
    let child = Scope::new(ScopeFields::default(), limits).unwrap();
    let id = child.digest(limits).unwrap();
    let names = ["first", "second"];
    let mut root = support::conditional_scope(true);
    let [left, right] = names.map(|name| {
        let node = NodeFields::new(name.parse().unwrap(), Operation::Scope(id));
        root.nodes.push(Node::new(node, limits).unwrap());
        Box::new(Expression::new(E::Status(name.parse().unwrap()), limits).unwrap())
    });
    root.postconditions = Expression::new(
        E::Binary {
            operator: BinaryOperator::Eq,
            left,
            right,
        },
        limits,
    )
    .unwrap();
    let mut fields = support::document(root).fields().clone();
    fields.scopes.insert(id, child);
    let owner = fields.root_scope;
    let source = CanonicalDocument::new(fields, limits).unwrap();
    let analyzed = crate::analyze_document(source.clone(), Default::default(), limits).unwrap();
    let plans = analyzed.graphs();
    let [first, last] = names.map(|name| ScopeUse::Node {
        scope: owner,
        node: name.parse().unwrap(),
    });
    let child = plans.plan(&first).unwrap();
    assert!(std::ptr::eq(child, plans.plan(&last).unwrap()));

    // Two stored analyses and three index entries, each with one entry byte.
    let analyses = plans.plan(&ScopeUse::Root).unwrap().bytes + child.bytes + 2;
    let indexes = 3 * (size_of::<ScopeUse>() + 1) + "firstsecond".len();
    let verify = |max_document_bytes| {
        verify_graphs(
            &source,
            analyzed.schemas(),
            &Limits {
                max_document_bytes,
                ..Default::default()
            },
        )
    };
    assert_eq!(verify(analyses + indexes).unwrap().plans().len(), 3);
    let rejected = verify(analyses + indexes - 1).err().unwrap();
    assert_eq!(rejected.scope_use, Some(last));
    assert_eq!(rejected.scope, Some(id));
    assert_eq!(rejected.cause.kind, K::Limit);
}
