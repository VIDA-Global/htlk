//! Only unconditional binary composition with a preserved operand is admissible.
use super::*;
#[cfg(test)]
mod tests;

fn truth(e: &Expression) -> bool {
    matches!(
        e.kind(),
        ExpressionKind::Literal(htlk_executable::ScalarLiteral::Boolean(true))
    )
}

pub(super) fn shape<'a>(
    old: &CanonicalDocument,
    new: &'a CanonicalDocument,
) -> Result<(&'a Scope, Vec<&'a Node>), RuntimeError> {
    tables(old, new)?;
    let old = old.fields();
    let new = new.fields();
    let root = &new.scopes[&new.root_scope];
    wrapper(root)?;
    for node in &root.fields().nodes {
        operand(node, &new.scopes)?;
    }
    edges(root)?;
    let preserved: Vec<_> = root
        .fields()
        .nodes
        .iter()
        .filter(|node| {
            matches!(node.fields().operation,Operation::Scope(d) if d==old.root_scope)
                && !fed_by_sibling(root, node)
        })
        .collect();
    if preserved.is_empty() {
        return Err(invalid());
    }
    Ok((root, preserved))
}

fn fed_by_sibling(root: &Scope, node: &Node) -> bool {
    root.fields().edges.iter().any(|edge|matches!((edge.source(),edge.destination()),(EdgeSource::Output{..},EdgeDestination::Input{node:target,..}) if target==node.id()))
}

fn tables(old: &CanonicalDocument, new: &CanonicalDocument) -> Result<(), RuntimeError> {
    let old = old.fields();
    let new = new.fields();
    if old.profile != new.profile {
        return Err(invalid());
    }
    macro_rules! preserved {
        ($table:ident) => {
            if old.$table.iter().any(|(k, v)| new.$table.get(k) != Some(v)) {
                return Err(invalid());
            }
        };
    }
    preserved!(scopes);
    preserved!(templates);
    preserved!(bindings);
    preserved!(libraries);
    preserved!(documents);
    preserved!(schema_uris);
    Ok(())
}

fn wrapper(root: &Scope) -> Result<(), RuntimeError> {
    let f = root.fields();
    if f.nodes.len() != 2
        || !f.carried.is_empty()
        || f.limits != ExecutionLimits::new()
        || !truth(&f.preconditions)
        || !truth(&f.postconditions)
    {
        return Err(invalid());
    }
    Ok(())
}

fn operand(n: &Node, scopes: &BTreeMap<Digest, Scope>) -> Result<(), RuntimeError> {
    let n = n.fields();
    let Operation::Scope(target) = n.operation else {
        return Err(invalid());
    };
    if !truth(&n.guard)
        || !truth(&n.preconditions)
        || !truth(&n.postconditions)
        || n.limits != ExecutionLimits::new()
        || n.inputs != scopes[&target].fields().inputs
        || n.outputs != scopes[&target].fields().outputs
    {
        return Err(invalid());
    }
    Ok(())
}

fn edges(root: &Scope) -> Result<(), RuntimeError> {
    let f = root.fields();
    let mut destinations = BTreeSet::new();
    for edge in &f.edges {
        if !truth(edge.guard()) {
            return Err(invalid());
        }
        let destination = format!("{:?}", edge.destination());
        if !destinations.insert(destination) {
            return Err(invalid());
        }
        match (edge.source(), edge.destination()) {
            (EdgeSource::Input(_), EdgeDestination::Input { .. })
            | (EdgeSource::Output { .. }, EdgeDestination::Output(_)) => {},
            (EdgeSource::Output { node: a, .. }, EdgeDestination::Input { node: b, .. })
                if a != b => {},
            _ => return Err(invalid()),
        }
    }
    Ok(())
}
