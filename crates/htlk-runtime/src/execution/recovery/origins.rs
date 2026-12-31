//! Resolve scope uses and invocation IDs against freshly admitted origins.
use super::*;
#[cfg(all(test, feature = "sqlite"))]
mod tests;
type Origin = (Arc<Executable>, Digest);

// One validation pass can visit the same definition across many iterations.
// Keys come only from admitted scopes. No checkpoint or authority survives
// the pass, and each stored identity is still compared independently.
pub(super) type NodeDigests = BTreeMap<(Digest, Digest, Identifier), Digest>;

pub(super) async fn scope(
    runtime: &Runtime,
    scope: &StoredRecord,
    artifacts: &mut BTreeSet<ArtifactId>,
) -> Result<(ScopeInstanceId, Origin), RuntimeError> {
    let id: ScopeInstanceId = scope.key.id.parse().map_err(RuntimeError::corrupt)?;
    let executable = runtime
        .admitted(digest(&scope.payload, "origin_executable")?)
        .await?;
    let definition = digest(&scope.payload, "definition_digest")?;
    let site = use_site(&scope.payload)?;
    let target = target(&executable, &site, definition)?;
    scope_inputs(
        runtime,
        scope,
        &executable,
        &target.fields().inputs,
        artifacts,
    )
    .await?;
    labels(&scope.payload, &runtime.config.limits)?;
    collect(&scope.payload, artifacts)?;
    Ok((id, (executable, definition)))
}

fn target<'a>(
    executable: &'a Executable,
    site: &ScopeUse,
    definition: Digest,
) -> Result<&'a htlk_executable::Scope, RuntimeError> {
    let expected = match site {
        ScopeUse::Root => executable.document().fields().root_scope,
        ScopeUse::Node { scope, node } => {
            let scope = executable
                .document()
                .fields()
                .scopes
                .get(scope)
                .ok_or_else(corrupt)?;
            match scope
                .fields()
                .nodes
                .iter()
                .find(|n| n.id() == node)
                .ok_or_else(corrupt)?
                .fields()
                .operation
            {
                Operation::Scope(d) | Operation::Loop { body: d, .. } => d,
                _ => return Err(corrupt()),
            }
        },
    };
    if expected != definition || executable.graphs().plan(site).is_none() {
        return Err(corrupt());
    }
    let target = executable
        .document()
        .fields()
        .scopes
        .get(&definition)
        .ok_or_else(corrupt)?;
    Ok(target)
}

fn status(scope: &StoredRecord) -> Result<String, RuntimeError> {
    let status = string(&scope.payload, "status")?;
    if !matches!(
        status.as_str(),
        "pending" | "active" | "succeeded" | "failed" | "cancelled"
    ) || scope.final_record != matches!(status.as_str(), "succeeded" | "failed" | "cancelled")
    {
        return Err(corrupt());
    }
    Ok(status)
}

async fn scope_inputs(
    runtime: &Runtime,
    scope: &StoredRecord,
    executable: &Executable,
    ports: &PortTable,
    artifacts: &mut BTreeSet<ArtifactId>,
) -> Result<(), RuntimeError> {
    let status = status(scope)?;
    if matches!(field(&scope.payload, "input_checkpoint")?, Value::Bytes(_)) {
        manifest(runtime, executable, scope, ports, artifacts).await?;
    } else if !matches!(status.as_str(), "pending" | "failed" | "cancelled")
        || !matches!(field(&scope.payload, "admitted_at_ms")?, Value::Null)
    {
        return Err(corrupt());
    }
    Ok(())
}

pub(super) fn resolve<'a>(
    definitions: &'a Definitions,
    node: &StoredRecord,
) -> Result<(ScopeInstanceId, &'a Executable, &'a Node), RuntimeError> {
    let scope: ScopeInstanceId = string(&node.payload, "scope_instance_id")?
        .parse()
        .map_err(RuntimeError::corrupt)?;
    let (executable, definition) = definitions.get(&scope).ok_or_else(corrupt)?;
    let local = string(&node.payload, "local_id")?;
    let definition = executable.document().fields().scopes[definition]
        .fields()
        .nodes
        .iter()
        .find(|n| n.id().as_str() == local)
        .ok_or_else(corrupt)?;
    Ok((scope, executable, definition))
}

fn identity(
    scope: ScopeInstanceId,
    executable: &Executable,
    definition: &Node,
    expected: Digest,
    node: &StoredRecord,
    limits: &Limits,
) -> Result<InvocationId, RuntimeError> {
    let id = InvocationId::new(scope, definition.id(), limits).map_err(RuntimeError::corrupt)?;
    if id.to_string() != node.key.id
        || digest(&node.payload, "origin_executable")? != executable.fingerprint()
        || digest(&node.payload, "definition_digest")? != expected
    {
        return Err(corrupt());
    }
    Ok(id)
}

pub(super) async fn invocation(
    runtime: &Runtime,
    definitions: &Definitions,
    digests: &mut NodeDigests,
    node: &StoredRecord,
    artifacts: &mut BTreeSet<ArtifactId>,
) -> Result<InvocationId, RuntimeError> {
    let (scope, executable, definition) = resolve(definitions, node)?;
    let limits = &runtime.config.limits;
    let expected = node_digest(digests, &definitions[&scope], definition, limits)?;
    let id = identity(scope, executable, definition, expected, node, limits)?;
    invocation_inputs(
        runtime,
        node,
        executable,
        &definition.fields().inputs,
        artifacts,
    )
    .await?;
    labels(&node.payload, &runtime.config.limits)?;
    collect(&node.payload, artifacts)?;
    check_child(definitions, node)?;
    Ok(id)
}

fn node_digest(
    digests: &mut NodeDigests,
    origin: &Origin,
    node: &Node,
    limits: &Limits,
) -> Result<Digest, RuntimeError> {
    use std::collections::btree_map::Entry;
    let key = (origin.0.fingerprint(), origin.1, node.id().clone());
    match digests.entry(key) {
        Entry::Occupied(entry) => Ok(*entry.get()),
        Entry::Vacant(entry) => {
            Ok(*entry.insert(node.digest(limits).map_err(RuntimeError::corrupt)?))
        },
    }
}

fn check_child(definitions: &Definitions, node: &StoredRecord) -> Result<(), RuntimeError> {
    if let Some(Value::Text(child)) = map(&node.payload)?.get("child_scope")
        && !definitions.contains_key(&child.parse().map_err(RuntimeError::corrupt)?)
    {
        return Err(corrupt());
    }
    Ok(())
}

async fn invocation_inputs(
    runtime: &Runtime,
    node: &StoredRecord,
    executable: &Executable,
    ports: &PortTable,
    artifacts: &mut BTreeSet<ArtifactId>,
) -> Result<(), RuntimeError> {
    let checkpoint =
        InvocationCheckpoint::parse(node, &runtime.config.limits).map_err(RuntimeError::corrupt)?;
    if !matches!(field(&node.payload, "input_checkpoint")?, Value::Null) {
        manifest(runtime, executable, node, ports, artifacts).await?;
    } else if checkpoint.is_admitted() {
        return Err(corrupt());
    }
    Ok(())
}
