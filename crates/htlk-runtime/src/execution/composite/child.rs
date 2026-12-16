//! Resolve and open one task or loop body after checking its preconditions.
use super::*;
use htlk_executable::{ExecutionLimits, Scope};
struct Child<'a> {
    definition: Digest,
    iteration: Option<u64>,
    initializers: Option<&'a [(Identifier, Identifier)]>,
    site: ScopeUse,
    target: &'a Scope,
    id: ScopeInstanceId,
    invocation: InvocationId,
}
struct Timing {
    effective: ExecutionLimits,
    now: i64,
    deadline: i64,
}
impl Composite<'_> {
    pub(super) async fn open(&self) -> Result<bool, RuntimeError> {
        let child = self.child()?;
        let Self {
            runtime,
            lease,
            parent,
            node,
            record,
            ..
        } = *self;
        let input_frame = step::frame(
            runtime,
            lease,
            parent,
            Some((&record.payload, &node.fields().inputs)),
            None,
        )
        .await?;
        let pre = input_frame.evaluate(
            &parent.executable,
            &child.site,
            &ExpressionSite::Preconditions,
        )?;
        if let Some(error) = step::condition_error(&pre, FailureCode::Preconditions) {
            return self.reject(&child, error, pre.influence).await;
        }
        self.publish(&child, pre.influence).await
    }
    async fn publish(
        &self,
        child: &Child<'_>,
        influence: SecurityLabels,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            record,
            ..
        } = *self;
        let timing = self.timing(child.target).await?;
        let carried = child.carried(record)?;
        let payload = self.payload(child, timing, carried, influence)?;
        let node_payload = child.link(record)?;
        let child_write = match self.pending(child.id).await? {
            Some(pending) => update(&pending, payload, false),
            None => insert(RecordFamily::Scope, child.id, payload, false),
        };
        step::commit(
            runtime,
            lease,
            format!("open-scope:{}:{}", record.key.id, record.revision),
            vec![child_write, update(record, node_payload, false)],
            None,
        )
        .await?;
        Ok(true)
    }
    fn child(&self) -> Result<Child<'_>, RuntimeError> {
        let Self {
            runtime,
            record,
            node,
            parent,
            ..
        } = *self;
        let invocation: InvocationId = record.key.id.parse().map_err(RuntimeError::invariant)?;
        let (definition, iteration, initializers) = match &node.fields().operation {
            Operation::Scope(definition) => (*definition, None, None),
            Operation::Loop {
                body, initializers, ..
            } => (
                *body,
                Some(iteration(record)?),
                Some(initializers.as_slice()),
            ),
            _ => return Err(err()),
        };
        let site = ScopeUse::Node {
            scope: digest(&parent.record.payload, "definition_digest")?,
            node: node.id().clone(),
        };
        let target = parent
            .executable
            .document()
            .fields()
            .scopes
            .get(&definition)
            .ok_or_else(err)?;
        let id = if let Some(index) = iteration {
            ScopeInstanceId::iteration(invocation, index, &runtime.config.limits)
        } else {
            ScopeInstanceId::child(invocation, &runtime.config.limits)
        }
        .map_err(RuntimeError::invariant)?;
        Ok(Child {
            definition,
            iteration,
            initializers,
            site,
            target,
            id,
            invocation,
        })
    }
    async fn pending(&self, id: ScopeInstanceId) -> Result<Option<StoredRecord>, RuntimeError> {
        let Self { runtime, lease, .. } = *self;
        match runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Scope, id))
            .await
        {
            Ok(pending) if string(&pending.payload, "status")? == "pending" => Ok(Some(pending)),
            Err(crate::store::StoreError::Missing) => Ok(None),
            Ok(_) => Err(err()),
            Err(error) => Err(error.into()),
        }
    }
    async fn reject(
        &self,
        child: &Child<'_>,
        error: RuntimeFailure,
        influence: SecurityLabels,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            record,
            parent,
            node,
            ..
        } = *self;
        let definition = child.definition;
        let mut diagnostic = step::contract_diagnostic(
            runtime,
            step::DiagnosticSite {
                scope: parent,
                node: Some(node),
                site: "preconditions",
                revision: record.revision,
            },
            &error,
            &influence,
        )?;
        diagnostic.payload = replace(
            &diagnostic.payload,
            [(
                "canonical_path",
                Value::Text(format!("/scopes/{definition}/preconditions")),
            )],
        )?;
        let mut writes = vec![diagnostic];
        if let Some(pending) = self.pending(child.id).await? {
            writes.push(update(
                &pending,
                replace(
                    &pending.payload,
                    [
                        ("status", Value::Text("failed".into())),
                        (
                            "failure",
                            error
                                .to_value(&runtime.config.limits)
                                .map_err(RuntimeError::invariant)?,
                        ),
                    ],
                )?,
                true,
            ))
        }
        step::finish_node(
            runtime,
            lease,
            record,
            NodeCompletion::Failed(error),
            influence,
            writes,
        )
        .await?;
        Ok(true)
    }
    async fn timing(&self, target: &Scope) -> Result<Timing, RuntimeError> {
        let Self {
            runtime, record, ..
        } = *self;
        let inherited = ExecutionLimits::from_value(
            field(&record.payload, "effective_limits")?,
            &runtime.config.limits,
        )
        .map_err(RuntimeError::invariant)?;
        let effective = crate::run::min_limits(&[&inherited, &target.fields().limits])?;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        let deadline = deadline(record, &effective, now)?;
        Ok(Timing {
            deadline,
            effective,
            now,
        })
    }
    fn payload(
        &self,
        child: &Child<'_>,
        timing: Timing,
        carried: Vec<(String, Value)>,
        influence: SecurityLabels,
    ) -> Result<Value, RuntimeError> {
        let Self {
            runtime,
            parent,
            record,
            ..
        } = *self;
        let mut payload = object([
            ("record_version", Value::Text("0.1".into())),
            (
                "definition_digest",
                Value::Text(child.definition.to_string()),
            ),
            (
                "origin_executable",
                Value::Text(parent.executable.fingerprint().to_string()),
            ),
            ("scope_use", encode_use(&child.site)),
            ("principal", Value::Text(parent.context.principal().into())),
            ("inputs", field(&record.payload, "inputs")?.clone()),
            (
                "input_checkpoint",
                field(&record.payload, "input_checkpoint")?.clone(),
            ),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
            ("status", Value::Text("active".into())),
            ("failure", Value::Null),
            ("admitted_at_ms", Value::Integer(timing.now)),
            ("deadline_ms", Value::Integer(timing.deadline)),
            (
                "effective_limits",
                timing
                    .effective
                    .to_value(&runtime.config.limits)
                    .map_err(RuntimeError::invariant)?,
            ),
            ("outputs", Value::Null),
            ("carried", Value::Map(Map::try_from_entries(carried)?)),
            (
                "parent_invocation",
                Value::Text(child.invocation.to_string()),
            ),
            (
                "run_context",
                field(&parent.record.payload, "run_context")?.clone(),
            ),
        ])?;
        if let Some(index) = child.iteration {
            payload = replace(
                &payload,
                [
                    ("loop_invocation", Value::Text(child.invocation.to_string())),
                    ("iteration", Value::Integer(index as i64)),
                ],
            )?;
        }
        Ok(payload)
    }
}
fn deadline(
    record: &StoredRecord,
    effective: &ExecutionLimits,
    now: i64,
) -> Result<i64, RuntimeError> {
    let deadline = now
        .checked_add(
            i64::try_from(effective.timeout_ms().ok_or_else(err)?)
                .map_err(RuntimeError::invariant)?,
        )
        .ok_or_else(err)?
        .min(number(&record.payload, "deadline_ms")?);
    Ok(deadline)
}
fn iteration(record: &StoredRecord) -> Result<u64, RuntimeError> {
    Ok(map(&record.payload)?
        .get("iteration")
        .and_then(|v| {
            if let Value::Integer(n) = v {
                Some(*n as u64)
            } else {
                None
            }
        })
        .unwrap_or(0))
}
impl Child<'_> {
    fn carried(&self, record: &StoredRecord) -> Result<Vec<(String, Value)>, RuntimeError> {
        let Self {
            iteration,
            initializers,
            ..
        } = *self;
        let mut carried = Vec::new();
        if let Some(initializers) = initializers {
            if iteration == Some(0) {
                for (name, input) in initializers {
                    carried.push((
                        name.to_string(),
                        map(field(&record.payload, "inputs")?)?
                            .get(input.as_str())
                            .ok_or_else(err)?
                            .clone(),
                    ));
                }
            } else {
                carried.extend(
                    map(field(&record.payload, "next")?)?
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.clone())),
                );
            }
        }
        Ok(carried)
    }
    fn link(&self, record: &StoredRecord) -> Result<Value, RuntimeError> {
        let Self { id, iteration, .. } = *self;
        let mut node_payload = replace(
            &record.payload,
            [
                ("child_scope", Value::Text(id.to_string())),
                (
                    "reason",
                    Value::Text(
                        if iteration.is_some() {
                            "iteration"
                        } else {
                            "scope"
                        }
                        .into(),
                    ),
                ),
            ],
        )?;
        if let Some(index) = iteration {
            node_payload = replace(&node_payload, [("iteration", Value::Integer(index as i64))])?;
        }
        Ok(node_payload)
    }
}
