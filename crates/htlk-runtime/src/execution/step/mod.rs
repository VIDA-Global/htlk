//! One fenced, replayable execution decision. Calculation happens on workers.
mod accept;
mod close;
mod operation;
pub(super) use accept::{OutputProposal, accept_node};
use close::close_scope;
use operation::operate;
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
    processing, working,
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
pub(super) mod tests;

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
    processing::check()?;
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
            if draft.barrier {
                return Err(StoreError::Conflict.into());
            }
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
    root: Option<ScopeInstanceId>,
    inputs: BTreeMap<ArtifactId, (crate::artifact::ArtifactMetadata, Vec<u8>)>,
    max_bytes: usize,
    // Points into steps, so overlay lookup never duplicates a payload.
    latest: BTreeMap<crate::store::RecordKey, (usize, usize)>,
    observed: i64,
    guards: std::collections::BTreeSet<String>,
    barrier: bool,
    steps: Vec<Transition>,
    blobs: Vec<PreparedArtifact>,
    by_id: BTreeMap<ArtifactId, usize>,
    bytes: usize,
    oversize: bool,
}

tokio::task_local! { static PURE_DRAFT: std::cell::RefCell<PureDraft>; }

impl PureDraft {
    // Only retain values explicitly selected and authorized before the first
    // private decision. A miss still forces publication before another read.
    fn retain_input(&mut self, value: &crate::artifact::AuthorizedValue, limits: &cbor::Limits) {
        if self.root.is_none() || !self.steps.is_empty() {
            return;
        }
        let Ok(bytes) = cbor::encode(&value.value, limits) else {
            return;
        };
        let Ok(metadata) = value.metadata.to_value(limits) else {
            return;
        };
        let Ok(encoded) = cbor::encode(&metadata, limits) else {
            return;
        };
        let cost = bytes
            .len()
            .saturating_add(encoded.len())
            .saturating_add(256);
        if cost <= self.max_bytes.saturating_sub(self.bytes) {
            self.bytes += cost;
            self.inputs.insert(
                value.metadata.artifact_id(),
                (value.metadata.clone(), bytes),
            );
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), RuntimeError> {
        if bytes > self.max_bytes.saturating_sub(self.bytes) {
            self.oversize = true;
            return Err(StoreError::Invalid.into());
        }
        self.bytes += bytes;
        Ok(())
    }

    fn push(&mut self, transition: Transition, limits: &cbor::Limits) -> Result<(), RuntimeError> {
        let context = &transition.context;
        self.charge(
            context
                .command_id
                .len()
                .saturating_add(context.actor.len())
                .saturating_add(context.causation.len())
                .saturating_add(128),
        )?;
        self.observed = self.observed.max(context.timestamp_ms);
        for (index, write) in transition.writes.iter().enumerate() {
            self.charge(
                cbor::encode(&write.payload, limits)?
                    .len()
                    .saturating_add(write.key.id.len().saturating_mul(2))
                    .saturating_add(128),
            )?;
            if let Some(previous) = self.record(&write.key)
                && (previous.final_record || write.expected_revision != Some(previous.revision))
            {
                return Err(StoreError::Conflict.into());
            }
            self.latest
                .insert(write.key.clone(), (self.steps.len(), index));
        }
        self.steps.push(transition);
        Ok(())
    }

    fn stage(&mut self, artifact: PreparedArtifact) -> Result<(), RuntimeError> {
        self.charge(artifact.bytes().len().saturating_add(128))?;
        let id = artifact.metadata().artifact_id();
        if self.by_id.insert(id, self.blobs.len()).is_some() {
            return Err(StoreError::Conflict.into());
        }
        self.blobs.push(artifact);
        Ok(())
    }

    fn record(&self, key: &crate::store::RecordKey) -> Option<StoredRecord> {
        let &(step, index) = self.latest.get(key)?;
        let write = self.steps.get(step)?.writes.get(index)?;
        Some(StoredRecord {
            key: key.clone(),
            revision: write.expected_revision.unwrap_or(0).checked_add(1)?,
            final_record: write.final_record,
            payload: write.payload.clone(),
        })
    }
}

/// Only calculation code may borrow private outputs. Host reads, inspection
/// and dispatch always go through committed storage.
pub(super) fn selected(
    reader: &crate::artifact::access::ArtifactReader,
    context: &HostContext,
    id: ArtifactId,
) -> Option<Result<crate::artifact::AuthorizedValue, RuntimeError>> {
    if let Ok(Some((metadata, bytes))) =
        PURE_DRAFT.try_with(|d| d.borrow().inputs.get(&id).cloned())
    {
        return Some(reader.authorize(context, &metadata).and_then(|()| {
            let value = metadata.verify_value(&bytes, reader.limits())?;
            Ok(crate::artifact::AuthorizedValue { metadata, value })
        }));
    }
    let proposal = PURE_DRAFT
        .try_with(|cell| {
            let mut draft = cell.borrow_mut();
            if let Some(&index) = draft.by_id.get(&id) {
                return Some(Ok((index, draft.blobs[index].metadata().clone())));
            }
            if !draft.steps.is_empty() {
                draft.barrier = true;
                return Some(Err(StoreError::Conflict.into()));
            }
            None
        })
        .ok()
        .flatten()?;
    Some(proposal.and_then(|(index, metadata)| {
        reader.authorize(context, &metadata)?;
        PURE_DRAFT.with(|cell| {
            let draft = cell.borrow();
            let bytes = draft.blobs[index].bytes();
            let value = metadata.verify_value(bytes, reader.limits())?;
            Ok(crate::artifact::AuthorizedValue { metadata, value })
        })
    }))
}

pub(super) async fn selected_value(
    runtime: &Runtime,
    context: &HostContext,
    id: ArtifactId,
) -> Result<crate::artifact::AuthorizedValue, RuntimeError> {
    let reader = runtime.artifact_reader();
    if let Some(value) = selected(&reader, context, id) {
        return value;
    }
    let value = reader.read(context, id).await?;
    let _ = PURE_DRAFT.try_with(|cell| cell.borrow_mut().retain_input(&value, reader.limits()));
    Ok(value)
}

async fn commit_one(
    runtime: &Runtime,
    lease: &RunLease,
    transition: Transition,
    blobs: Vec<PreparedArtifact>,
) -> Result<(), RuntimeError> {
    let retained = working::with(|_| working::scheduling_writes(&transition));
    let sequence = working::with(|set| set.sequence).filter(|sequence| *sequence > 0);
    let hint = super::control::earliest(&transition.writes);
    processing::check()?;
    let receipt = runtime
        .store
        .commit_execution(lease, transition, sequence, blobs, processing::deadline())
        .await?;
    if let Some(retained) = retained {
        working::with(|set| {
            set.committed(receipt.sequence, retained, &runtime.config.limits);
            set.note_deadline(hint);
        });
    }
    Ok(())
}

async fn decision_time(runtime: &Runtime) -> Result<i64, RuntimeError> {
    let now = runtime.clock.now_ms()?;
    if let Ok(observed) = PURE_DRAFT.try_with(|draft| {
        let mut draft = draft.borrow_mut();
        draft.observed = draft.observed.max(now);
        draft.observed
    }) {
        return Ok(observed);
    }
    Ok(runtime.store.coordinator_time(now).await?)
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
    if key.family == RecordFamily::Guard
        && let Ok(result) = PURE_DRAFT.try_with(|draft| {
            let mut draft = draft.borrow_mut();
            if !draft.guards.contains(&key.id) {
                return Err(StoreError::Missing);
            }
            if !draft.steps.is_empty() {
                draft.barrier = true;
                return Err(StoreError::Conflict);
            }
            Ok(())
        })
    {
        result?;
    }
    let record = runtime.store.record(lease.run_id(), key).await?;
    working::with(|set| set.retain(record.clone(), &runtime.config.limits));
    Ok(record)
}

fn due(value: &Value, now: i64) -> Result<bool, RuntimeError> {
    Ok(matches!(map(value)?.get("deadline_ms"),Some(Value::Integer(deadline))if now>=*deadline))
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

async fn is_root(
    runtime: &Runtime,
    lease: &RunLease,
    scope: &ScopeState,
) -> Result<bool, RuntimeError> {
    if let Ok(root) = PURE_DRAFT.try_with(|cell| cell.borrow().root) {
        return Ok(root.ok_or_else(err)? == scope.id);
    }
    Ok(runtime.store.run_header(lease.run_id()).await?.root_scope == scope.id)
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
                error
                    .to_value(&runtime.config.limits)
                    .map_err(RuntimeError::invariant)?,
            ),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
        ],
    )?;
    let root = is_root(runtime, lease, scope).await?;
    writes.push(update(&scope.record, payload, true));
    commit(
        runtime,
        lease,
        format!("scope-fail:{}:{}", scope.id, scope.record.revision),
        writes,
        if root {
            Some(RunStatus::Failed)
        } else {
            None
        },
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
        crate::execution::control::Target::Scope(scope.id.to_string()),
        code,
        false,
        vec![],
    )
    .await
}
