//! Prepare root, mounted operand and pending sibling checkpoints together.
use super::*;
impl Mount<'_> {
    pub(super) fn records(&self, response: Value) -> Result<Vec<RecordWrite>, RuntimeError> {
        let Attempt {
            runtime,
            command,
            root,
            new,
            ..
        } = *self.attempt;
        let id = self.previous.id;
        let old_scope = &self.previous.scope;
        let mount = self.mount;
        let Selection {
            manifest,
            preserved,
            ..
        } = &self.selection;
        let root_payload = self.root_payload()?;
        let mut writes = vec![
            insert(RecordFamily::Scope, id, root_payload, false),
            update(
                old_scope,
                replace(
                    &old_scope.payload,
                    [("parent_invocation", Value::Text(mount.to_string()))],
                )?,
                false,
            ),
            host::receipt(runtime, command, response)?,
        ];
        for node in &root.fields().nodes {
            let invocation = InvocationId::new(id, node.id(), &runtime.config.limits)
                .map_err(RuntimeError::invariant)?;
            let mut payload = node_payload(runtime, id, new, node, manifest.influence_labels())?;
            if node.id() == preserved.id() {
                payload = self.mounted(&payload)?;
            } else {
                writes.push(self.sibling(node, invocation)?);
            }
            writes.push(insert(RecordFamily::Invocation, invocation, payload, false));
        }
        Ok(writes)
    }
    fn root_payload(&self) -> Result<Value, RuntimeError> {
        let Attempt { runtime, new, .. } = *self.attempt;
        let Previous {
            scope: old_scope,
            generation,
            ..
        } = &self.previous;
        let manifest = &self.selection.manifest;
        let execution_context = &self.execution_context;
        let root_payload = object([
            ("record_version", Value::Text("0.1".into())),
            (
                "definition_digest",
                Value::Text(new.document().fields().root_scope.to_string()),
            ),
            (
                "origin_executable",
                Value::Text(new.fingerprint().to_string()),
            ),
            ("scope_use", encode_use(&ScopeUse::Root)),
            (
                "principal",
                Value::Text(execution_context.principal().into()),
            ),
            ("inputs", manifest.to_value(&runtime.config.limits)?),
            (
                "input_checkpoint",
                Value::Bytes(manifest.encode(&runtime.config.limits)?),
            ),
            (
                "influence_labels",
                manifest
                    .influence_labels()
                    .to_value(&runtime.config.limits)?,
            ),
            ("status", Value::Text("active".into())),
            ("failure", Value::Null),
            ("precondition", Value::Bool(true)),
            ("admitted_at_ms", Value::Integer(self.now)),
            ("deadline_ms", Value::Integer(self.deadline)),
            (
                "effective_limits",
                field(&self.usage.payload, "limits")?.clone(),
            ),
            ("outputs", Value::Null),
            ("children_instantiated", Value::Bool(true)),
            (
                "run_context",
                field(&old_scope.payload, "run_context")?.clone(),
            ),
            ("extension_number", Value::Integer(*generation)),
        ])?;
        Ok(root_payload)
    }
    fn mounted(&self, payload: &Value) -> Result<Value, RuntimeError> {
        let Previous {
            scope: old_scope,
            original,
            ..
        } = &self.previous;
        let header = self.attempt.header;
        replace(
            payload,
            [
                ("status", Value::Text("active".into())),
                ("reason", Value::Text("mounted_scope".into())),
                ("inputs", field(&old_scope.payload, "inputs")?.clone()),
                (
                    "input_checkpoint",
                    field(&old_scope.payload, "input_checkpoint")?.clone(),
                ),
                ("input_hash", Value::Text(original.input_hash().to_string())),
                ("child_scope", Value::Text(header.root_scope.to_string())),
                (
                    "admitted_at_ms",
                    field(&old_scope.payload, "admitted_at_ms")?.clone(),
                ),
                (
                    "deadline_ms",
                    field(&old_scope.payload, "deadline_ms")?.clone(),
                ),
                (
                    "effective_limits",
                    field(&old_scope.payload, "effective_limits")?.clone(),
                ),
                (
                    "influence_labels",
                    field(&old_scope.payload, "influence_labels")?.clone(),
                ),
            ],
        )
    }
    fn sibling(&self, node: &Node, invocation: InvocationId) -> Result<RecordWrite, RuntimeError> {
        let Attempt { runtime, new, .. } = *self.attempt;
        let old_scope = &self.previous.scope;
        let execution_context = &self.execution_context;
        let manifest = &self.selection.manifest;
        let Operation::Scope(definition) = node.fields().operation else {
            return Err(invalid());
        };
        let sibling = ScopeInstanceId::child(invocation, &runtime.config.limits)
            .map_err(RuntimeError::invariant)?;
        Ok(insert(
            RecordFamily::Scope,
            sibling,
            object([
                ("record_version", Value::Text("0.1".into())),
                ("definition_digest", Value::Text(definition.to_string())),
                (
                    "origin_executable",
                    Value::Text(new.fingerprint().to_string()),
                ),
                (
                    "scope_use",
                    encode_use(&ScopeUse::Node {
                        scope: new.document().fields().root_scope,
                        node: node.id().clone(),
                    }),
                ),
                (
                    "principal",
                    Value::Text(execution_context.principal().into()),
                ),
                ("status", Value::Text("pending".into())),
                ("inputs", Value::Null),
                ("input_checkpoint", Value::Null),
                ("outputs", Value::Null),
                ("failure", Value::Null),
                ("admitted_at_ms", Value::Null),
                ("deadline_ms", Value::Null),
                ("effective_limits", Value::Null),
                (
                    "influence_labels",
                    manifest
                        .influence_labels()
                        .to_value(&runtime.config.limits)?,
                ),
                ("parent_invocation", Value::Text(invocation.to_string())),
                (
                    "run_context",
                    field(&old_scope.payload, "run_context")?.clone(),
                ),
            ])?,
            false,
        ))
    }
}
fn node_payload(
    runtime: &Runtime,
    scope: ScopeInstanceId,
    executable: &VerifiedExecutable<'_>,
    node: &Node,
    labels: &SecurityLabels,
) -> Result<Value, RuntimeError> {
    object([
        ("record_version", Value::Text("0.1".into())),
        ("scope_instance_id", Value::Text(scope.to_string())),
        ("local_id", Value::Text(node.id().to_string())),
        (
            "definition_digest",
            Value::Text(
                node.digest(&runtime.config.limits)
                    .map_err(RuntimeError::invariant)?
                    .to_string(),
            ),
        ),
        (
            "origin_executable",
            Value::Text(executable.fingerprint().to_string()),
        ),
        ("status", Value::Text("pending".into())),
        ("reason", Value::Text("guard".into())),
        ("inputs", Value::Null),
        ("input_checkpoint", Value::Null),
        ("input_hash", Value::Null),
        ("outputs", Value::Null),
        ("failure", Value::Null),
        ("influence_labels", labels.to_value(&runtime.config.limits)?),
        ("admitted_at_ms", Value::Null),
        ("deadline_ms", Value::Null),
        ("effective_limits", Value::Null),
        ("child_scope", Value::Null),
    ])
}
