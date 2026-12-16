//! One fenced, replayable execution decision. Calculation happens on workers.
mod admission;
mod diagnostics;
use admission::admit;
pub(super) use diagnostics::{
    DiagnosticSite, binding_writes, condition_error, contract_diagnostic, validation_diagnostics,
};
mod batch;
mod schedule;
pub(super) use schedule::tick;
#[cfg(all(test, feature = "sqlite"))]
use schedule::tick_observed;
mod selection;
use super::{
    boundary::{Boundary, validate_selected},
    checkpoint::{InvocationCheckpoint, NodeCompletion},
    frame::Frame,
    model::*,
    working,
};
use crate::{
    EvaluationValue, HostContext, Runtime, RuntimeError,
    artifact::{ArtifactInput, ArtifactProducer, PreparedArtifact},
    binding::{
        self, AdmissionDecision, BindingDecision, GuardEvaluation, GuardState, LabeledSource,
    },
    failure::{FailureCode, RuntimeFailure},
    identity::{ArtifactId, InvocationId, ScopeInstanceId},
    records::{RunStatus, SecurityLabels, SourceState},
    store::{
        RecordFamily, RecordWrite, RunLease, StoreError, StoredRecord, Transition,
        TransitionContext,
    },
};
use htlk_analyzer::{ExpressionSite, ScopeUse};
use htlk_executable::{
    EdgeDestination, EdgeSource, ExecutionLimits, ExpressionKind, Identifier, Node, Operation,
    PortTable, ScalarLiteral, Scope, ValueReference,
    cbor::{self, Map, Value},
};
use selection::guard;
pub(super) use selection::{bindings, frame};
use std::{collections::BTreeMap, sync::Arc};

#[cfg(all(test, feature = "sqlite"))]
mod tests;

#[derive(Clone)]
pub(super) struct ScopeState {
    pub record: StoredRecord,
    pub executable: Arc<crate::VerifiedExecutable<'static>>,
    pub definition: Scope,
    pub site: ScopeUse,
    pub id: ScopeInstanceId,
    pub context: HostContext,
    pub nodes: BTreeMap<Identifier, StoredRecord>,
}
#[derive(Debug)]
pub(super) enum Progress {
    Changed,
    Blocked,
    Quiescent { sequence: i64, wake_at: i64 },
    Terminal,
}
pub(super) async fn commit(
    runtime: &Runtime,
    lease: &RunLease,
    command: String,
    writes: Vec<RecordWrite>,
    status: Option<RunStatus>,
) -> Result<(), RuntimeError> {
    commit_with_blobs(runtime, lease, command, writes, status, Vec::new()).await
}

async fn commit_with_blobs(
    runtime: &Runtime,
    lease: &RunLease,
    command: String,
    writes: Vec<RecordWrite>,
    status: Option<RunStatus>,
    blobs: Vec<PreparedArtifact>,
) -> Result<(), RuntimeError> {
    let now = runtime.clock.now_ms()?;
    let transition = Transition {
        context: TransitionContext {
            command_id: command,
            actor: lease.owner().into(),
            causation: "execution".into(),
            timestamp_ms: now,
        },
        writes,
        next_status: status,
        root: None,
        expected_fingerprint: None,
    };
    if PURE_DRAFT.try_with(|_| ()).is_ok() {
        return PURE_DRAFT.with(|draft| {
            let mut draft = draft.borrow_mut();
            for blob in blobs {
                draft.stage(blob)?;
            }
            draft.push(transition, &runtime.config.limits)
        });
    }
    commit_one(runtime, lease, transition, blobs).await
}

#[derive(Default)]
struct PureDraft {
    steps: Vec<Transition>,
    blobs: Vec<PreparedArtifact>,
    bytes: usize,
    oversize: bool,
}
tokio::task_local! { static PURE_DRAFT: std::cell::RefCell<PureDraft>; }

impl PureDraft {
    fn charge(&mut self, bytes: usize) -> Result<(), RuntimeError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > 1024 * 1024 {
            self.oversize = true;
            return Err(StoreError::Invalid.into());
        }
        Ok(())
    }

    fn push(&mut self, transition: Transition, limits: &cbor::Limits) -> Result<(), RuntimeError> {
        for write in &transition.writes {
            self.charge(
                cbor::encode(&write.payload, limits)?
                    .len()
                    .saturating_add(write.key.id.len())
                    .saturating_add(128),
            )?;
        }
        self.steps.push(transition);
        Ok(())
    }

    fn stage(&mut self, artifact: PreparedArtifact) -> Result<(), RuntimeError> {
        self.charge(artifact.bytes().len())?;
        self.blobs.push(artifact);
        Ok(())
    }

    fn record(&self, key: &crate::store::RecordKey) -> Option<StoredRecord> {
        let write = self
            .steps
            .iter()
            .rev()
            .flat_map(|step| &step.writes)
            .find(|write| &write.key == key)?;
        Some(StoredRecord {
            key: key.clone(),
            revision: write.expected_revision.unwrap_or(0).checked_add(1)?,
            final_record: write.final_record,
            payload: write.payload.clone(),
        })
    }
}

async fn commit_one(
    runtime: &Runtime,
    lease: &RunLease,
    transition: Transition,
    blobs: Vec<PreparedArtifact>,
) -> Result<(), RuntimeError> {
    let retained = working::with(|_| {
        transition
            .writes
            .iter()
            .filter(|write| {
                matches!(
                    write.key.family,
                    RecordFamily::Invocation | RecordFamily::Guard | RecordFamily::Scope
                )
            })
            .cloned()
            .collect::<Vec<_>>()
    });
    let sequence = working::with(|set| set.sequence).filter(|sequence| *sequence > 0);
    let hint = super::control::earliest(&transition.writes);
    let receipt = runtime
        .store
        .commit_with_artifacts(lease, transition, sequence, blobs)
        .await?;
    if let Some(retained) = retained {
        working::with(|set| {
            set.committed(receipt.sequence, retained, &runtime.config.limits);
            set.note_deadline(hint);
        });
    }
    Ok(())
}

async fn scheduling_record(
    runtime: &Runtime,
    lease: &RunLease,
    key: &crate::store::RecordKey,
) -> Result<StoredRecord, StoreError> {
    if let Ok(Some(record)) = PURE_DRAFT.try_with(|draft| draft.borrow().record(key)) {
        return Ok(record);
    }
    if let Some(record) = working::with(|set| set.get(key)).flatten() {
        return Ok(record);
    }
    let record = runtime.store.record(lease.run_id(), key).await?;
    working::with(|set| set.retain(record.clone(), &runtime.config.limits));
    Ok(record)
}

fn due(value: &Value, now: i64) -> Result<bool, RuntimeError> {
    Ok(matches!(map(value)?.get("deadline_ms"),Some(Value::Integer(deadline))if now>=*deadline))
}
async fn operate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
) -> Result<bool, RuntimeError> {
    match &node.fields().operation {
        Operation::Eval(_) => {
            let frame = frame(
                runtime,
                lease,
                scope,
                Some((&record.payload, &node.fields().inputs)),
                None,
            )
            .await?;
            let evaluated = frame.evaluate(
                &scope.executable,
                &scope.site,
                &ExpressionSite::Eval(node.id().clone()),
            )?;
            let result = match evaluated.result {
                Ok(result) => result.value,
                Err(error) => {
                    finish_failure(runtime, lease, record, error.code(), evaluated.influence)
                        .await?;
                    return Ok(true);
                }
            };
            if matches!(result, EvaluationValue::Pending) {
                return Ok(false);
            }
            let value = match result {
                EvaluationValue::Present(value) => {
                    object([("state", Value::Text("value".into())), ("value", value)])?
                }
                EvaluationValue::Absent => absent()?,
                EvaluationValue::Pending => return Err(err()),
            };
            let proposed = Value::Map(Map::try_from_entries([("value".into(), value)])?);
            accept_node(
                runtime,
                lease,
                scope,
                node,
                record,
                OutputProposal {
                    values: &proposed,
                    influence: evaluated.influence,
                    parents: vec![],
                },
            )
            .await?;
            Ok(true)
        }
        Operation::Scope(_) | Operation::Loop { .. } => {
            super::composite::operate(runtime, lease, scope, node, record).await
        }
        Operation::Wait { .. } => {
            match super::waits::operate(runtime, lease, scope, node, record).await {
                Ok(changed) => Ok(changed),
                Err(error @ RuntimeError::Storage(_)) => Err(error),
                Err(error) => {
                    finish_failure(
                        runtime,
                        lease,
                        record,
                        error.code(),
                        labels(&record.payload, &runtime.config.limits)?,
                    )
                    .await?;
                    Ok(true)
                }
            }
        }
        Operation::Mcp { .. } => {
            match super::mcp::operate(runtime, lease, scope, node, record).await {
                Ok(changed) => Ok(changed),
                Err(error @ RuntimeError::Storage(_)) => Err(error),
                Err(error) => {
                    finish_failure(
                        runtime,
                        lease,
                        record,
                        error.code(),
                        labels(&record.payload, &runtime.config.limits)?,
                    )
                    .await?;
                    Ok(true)
                }
            }
        }
    }
}
pub(super) struct OutputProposal<'a> {
    pub values: &'a Value,
    pub influence: SecurityLabels,
    pub parents: Vec<ArtifactId>,
}
pub(super) async fn accept_node(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
    proposal: OutputProposal<'_>,
) -> Result<(), RuntimeError> {
    let OutputProposal {
        values: proposed,
        influence,
        parents,
    } = proposal;
    let mut parents = parents;
    for (_, input) in map(field(&record.payload, "inputs")?)?.iter() {
        if let Some(id) = entry(input)? {
            parents.push(id)
        }
    }
    let mut artifacts = Vec::new();
    let mut outputs = Vec::new();
    let invocation: InvocationId = record.key.id.parse().map_err(|_| err())?;
    let now = runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?;
    for (port, declared) in node.fields().outputs.iter() {
        let value = map(proposed)?.get(port.as_str()).ok_or_else(err)?;
        if text(field(value, "state")?)? == "absent" {
            if declared.required() {
                return finish_failure(
                    runtime,
                    lease,
                    record,
                    FailureCode::OutputMissing,
                    influence,
                )
                .await;
            }
            outputs.push((port.to_string(), absent()?));
            continue;
        }
        let value = if let Some(value) = map(value)?.get("value") {
            value.clone()
        } else {
            runtime
                .read_artifact(&scope.context, entry(value)?.ok_or_else(err)?)
                .await?
                .value
        };
        let artifact = match PreparedArtifact::new(
            &scope.executable,
            ArtifactInput {
                producer: ArtifactProducer::NodeOutput {
                    invocation_id: invocation,
                    port: port.clone(),
                },
                value_type: declared.value_type(),
                value: &value,
                input_artifact_ids: parents.clone(),
                security_labels: influence.clone(),
                accepted_at: now,
            },
            &runtime.config.limits,
        ) {
            Ok(value) => value,
            Err(error) => {
                return finish_failure(
                    runtime,
                    lease,
                    record,
                    error.code(crate::failure::FailureBoundary::Output),
                    influence,
                )
                .await;
            }
        };
        outputs.push((
            port.to_string(),
            present(artifact.metadata().artifact_id())?,
        ));
        artifacts.push(artifact);
    }
    let mut frame = frame(
        runtime,
        lease,
        scope,
        Some((&record.payload, &node.fields().inputs)),
        Some((proposed, &node.fields().outputs)),
    )
    .await?;
    frame.influence.base = influence.clone();
    let post = frame.evaluate(
        &scope.executable,
        &scope.site,
        &ExpressionSite::NodePostconditions(node.id().clone()),
    )?;
    let influence = influence.union(&post.influence, &runtime.config.limits)?;
    if let Some(error) = condition_error(&post, FailureCode::Postconditions) {
        let diagnostic = contract_diagnostic(
            runtime,
            DiagnosticSite {
                scope,
                node: Some(node),
                site: "postconditions",
                revision: record.revision,
            },
            &error,
            &influence,
        )?;
        if matches!(node.fields().operation, Operation::Mcp { .. }) {
            commit(
                runtime,
                lease,
                format!("contract:{}:{}", record.key.id, record.revision),
                vec![diagnostic],
                None,
            )
            .await?;
            return Err(error.into());
        }
        return finish_node(
            runtime,
            lease,
            record,
            NodeCompletion::Failed(error),
            influence,
            vec![diagnostic],
        )
        .await;
    }
    // Rebuild after the contract to include all additional control influence.
    let mut writes = Vec::new();
    let mut final_outputs = Vec::new();
    let mut blobs = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        let metadata = artifact.metadata();
        let value = metadata.verify_value(artifact.bytes(), &runtime.config.limits)?;
        let artifact = PreparedArtifact::new(
            &scope.executable,
            ArtifactInput {
                producer: metadata.producer().clone(),
                value_type: metadata.value_type(),
                value: &value,
                input_artifact_ids: metadata.input_artifact_ids().to_vec(),
                security_labels: influence.clone(),
                accepted_at: runtime
                    .store
                    .coordinator_time(runtime.clock.now_ms()?)
                    .await?,
            },
            &runtime.config.limits,
        )?;
        let port = match artifact.metadata().producer() {
            ArtifactProducer::NodeOutput { port, .. } => port.to_string(),
            _ => return Err(err()),
        };
        final_outputs.push((port, present(artifact.metadata().artifact_id())?));
        writes.push(insert(
            RecordFamily::Artifact,
            artifact.metadata().artifact_id(),
            artifact.metadata().to_value(&runtime.config.limits)?,
            true,
        ));
        blobs.push(artifact);
    }
    for (port, value) in outputs {
        if entry(&value)?.is_none() {
            final_outputs.push((port, value));
        }
    }
    let payload = replace(
        &record.payload,
        [
            ("status", Value::Text("succeeded".into())),
            ("reason", Value::Null),
            ("outputs", Value::Map(Map::try_from_entries(final_outputs)?)),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
        ],
    )?;
    let fresh = runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?;
    if due(&record.payload, fresh)? || due(&scope.record.payload, fresh)? {
        return finish_failure(runtime, lease, record, FailureCode::Timeout, influence).await;
    }
    writes.push(update(record, payload, true));
    commit_with_blobs(
        runtime,
        lease,
        format!("succeed:{}:{}", record.key.id, record.revision),
        writes,
        None,
        blobs,
    )
    .await
}
pub(super) async fn finish_failure(
    runtime: &Runtime,
    lease: &RunLease,
    record: &StoredRecord,
    code: FailureCode,
    influence: SecurityLabels,
) -> Result<(), RuntimeError> {
    finish_node(
        runtime,
        lease,
        record,
        NodeCompletion::Failed(RuntimeFailure::new(code)),
        influence,
        vec![],
    )
    .await
}
pub(super) async fn finish_node(
    runtime: &Runtime,
    lease: &RunLease,
    record: &StoredRecord,
    completion: NodeCompletion,
    influence: SecurityLabels,
    mut writes: Vec<RecordWrite>,
) -> Result<(), RuntimeError> {
    let status = completion.status();
    let payload = replace(
        &record.payload,
        [
            ("status", Value::Text(status.into())),
            ("reason", Value::Null),
            ("failure", completion.failure_value(&runtime.config.limits)?),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
        ],
    )?;
    writes.push(update(record, payload, true));
    commit(
        runtime,
        lease,
        format!("{status}:{}:{}", record.key.id, record.revision),
        writes,
        None,
    )
    .await
}
async fn close_scope(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
) -> Result<bool, RuntimeError> {
    if map(&scope.record.payload)?.get("loop_invocation").is_some() {
        return super::composite::close_iteration(runtime, lease, scope).await;
    }
    let destinations = scope
        .definition
        .fields()
        .outputs
        .iter()
        .map(|(port, _)| (port.clone(), EdgeDestination::Output(port.clone())))
        .collect();
    let (selected, writes) = bindings(runtime, lease, scope, destinations).await?;
    if !writes.is_empty() {
        commit(
            runtime,
            lease,
            format!(
                "scope-guards:{}",
                writes
                    .iter()
                    .map(|w| w.key.id.as_str())
                    .collect::<Vec<_>>()
                    .join("|")
            ),
            writes,
            None,
        )
        .await?;
        return Ok(true);
    }
    if selected.values().any(BindingDecision::is_pending) {
        return Ok(false);
    }
    let mut boundary_writes = binding_writes(scope.id, "$outputs", &selected, runtime)?;
    let influence = SecurityLabels::combine(
        std::iter::once(&labels(&scope.record.payload, &runtime.config.limits)?)
            .chain(selected.values().map(BindingDecision::influence))
            .chain(
                scope
                    .nodes
                    .values()
                    .map(|node| labels(&node.payload, &runtime.config.limits))
                    .collect::<Result<Vec<_>, _>>()?
                    .iter(),
            ),
        &runtime.config.limits,
    )?;
    let validation = validate_selected(
        runtime,
        scope,
        &scope.definition.fields().outputs,
        &selected,
        &influence,
        Boundary::Output,
    )
    .await?;
    let manifest = match validation {
        Ok(manifest) => manifest,
        Err(rejected) => {
            boundary_writes.extend(validation_diagnostics(
                runtime,
                scope,
                None,
                "outputs",
                &rejected.diagnostics,
                &influence,
            )?);
            scope_failure_with(
                runtime,
                lease,
                scope,
                rejected.primary,
                influence,
                boundary_writes,
            )
            .await?;
            return Ok(true);
        }
    };
    let frame = frame(
        runtime,
        lease,
        scope,
        None,
        Some((
            &manifest.to_value(&runtime.config.limits)?,
            &scope.definition.fields().outputs,
        )),
    )
    .await?;
    let post = frame.evaluate(
        &scope.executable,
        &scope.site,
        &ExpressionSite::Postconditions,
    )?;
    let influence = manifest
        .influence_labels()
        .union(&post.influence, &runtime.config.limits)?;
    if let Some(error) = condition_error(&post, FailureCode::Postconditions) {
        boundary_writes.push(contract_diagnostic(
            runtime,
            DiagnosticSite {
                scope,
                node: None,
                site: "postconditions",
                revision: scope.record.revision,
            },
            &error,
            &influence,
        )?);
        scope_failure_with(runtime, lease, scope, error, influence, boundary_writes).await?;
        return Ok(true);
    }
    let payload = replace(
        &scope.record.payload,
        [
            ("status", Value::Text("succeeded".into())),
            ("outputs", manifest.to_value(&runtime.config.limits)?),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
        ],
    )?;
    let root = runtime.store.run_header(lease.run_id()).await?.root_scope == scope.id;
    let fresh = runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?;
    if due(&scope.record.payload, fresh)? {
        stop_scope(runtime, lease, scope, FailureCode::Timeout).await?;
        return Ok(true);
    }
    boundary_writes.push(update(&scope.record, payload, true));
    commit(
        runtime,
        lease,
        format!("scope-succeed:{}:{}", scope.id, scope.record.revision),
        boundary_writes,
        if root {
            Some(RunStatus::Succeeded)
        } else {
            None
        },
    )
    .await?;
    Ok(true)
}
pub(super) async fn scope_failure_with(
    runtime: &Runtime,
    lease: &RunLease,
    scope: &ScopeState,
    error: RuntimeFailure,
    influence: SecurityLabels,
    mut writes: Vec<RecordWrite>,
) -> Result<(), RuntimeError> {
    let payload = replace(
        &scope.record.payload,
        [
            ("status", Value::Text("failed".into())),
            (
                "failure",
                error.to_value(&runtime.config.limits).map_err(|_| err())?,
            ),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
        ],
    )?;
    let root = runtime.store.run_header(lease.run_id()).await?.root_scope == scope.id;
    writes.push(update(&scope.record, payload, true));
    commit(
        runtime,
        lease,
        format!("scope-fail:{}:{}", scope.id, scope.record.revision),
        writes,
        if root { Some(RunStatus::Failed) } else { None },
    )
    .await
}
async fn stop_scope(
    runtime: &Runtime,
    lease: &RunLease,
    scope: &ScopeState,
    code: FailureCode,
) -> Result<(), RuntimeError> {
    super::control::stop(
        runtime,
        lease,
        Some(&scope.id.to_string()),
        None,
        code,
        false,
        vec![],
    )
    .await
}
