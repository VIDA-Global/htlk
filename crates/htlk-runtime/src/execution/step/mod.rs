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
pub(super) use batch::fold_response;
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
    pub definition: ScopeDefinition,
    pub site: ScopeUse,
    pub id: ScopeInstanceId,
    pub context: HostContext,
    pub nodes: BTreeMap<Identifier, StoredRecord>,
}

// A tick holds the immutable, admitted document for its entire lifetime.
// Copying its expression tree on every visit scales with graph size even
// when the only change is one invocation. Live checkpoints stay separate.
#[derive(Clone)]
pub(super) struct ScopeDefinition(Definition);

#[derive(Clone)]
enum Definition {
    Pinned(
        Arc<crate::VerifiedExecutable<'static>>,
        htlk_executable::digest::Digest,
    ),
    Owned(Arc<Scope>),
}

impl ScopeDefinition {
    fn pinned(
        executable: &Arc<crate::VerifiedExecutable<'static>>,
        id: htlk_executable::digest::Digest,
    ) -> Result<Self, RuntimeError> {
        if !executable.document().fields().scopes.contains_key(&id) {
            return Err(err());
        }
        Ok(Self(Definition::Pinned(Arc::clone(executable), id)))
    }
}

impl From<Scope> for ScopeDefinition {
    fn from(scope: Scope) -> Self {
        Self(Definition::Owned(Arc::new(scope)))
    }
}

impl std::ops::Deref for ScopeDefinition {
    type Target = Scope;

    fn deref(&self) -> &Scope {
        match &self.0 {
            // Only pinned() constructs this pair, after checking membership
            // in this exact immutable document.
            Definition::Pinned(executable, id) => &executable.document().fields().scopes[id],
            Definition::Owned(scope) => scope,
        }
    }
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
    checks: LocalChecks,
    guard_frame: Option<Box<selection::GuardFrame>>,
    max_bytes: usize,
    guard_bytes: usize,
    scope_deadline: Option<i64>,
    needs_visibility: bool,
    steps: Vec<Transition>,
    blobs: Vec<PreparedArtifact>,
    bytes: usize,
    oversize: bool,
}

tokio::task_local! { static PURE_DRAFT: std::cell::RefCell<PureDraft>; }

// Bounded successful checks per speculative group. Never retain an
// outcome, a meter or a cross-request reference to a customer's data.
#[derive(Default)]
pub(crate) struct LocalChecks {
    pub(crate) json: std::collections::VecDeque<(Value, usize, cbor::Limits)>,
    pub(crate) regex:
        std::collections::VecDeque<(String, String, htlk_analyzer::RegexOptions, regex::Regex)>,
}

pub(crate) fn with_checks<R>(f: impl FnOnce(&mut LocalChecks) -> R) -> Option<R> {
    PURE_DRAFT
        .try_with(|draft| draft.try_borrow_mut().ok().map(|mut d| f(&mut d.checks)))
        .ok()
        .flatten()
}

pub(super) fn drafting() -> bool {
    PURE_DRAFT.try_with(|_| ()).is_ok()
}

/// Restrict speculative reads to the worker evaluating this one local draft.
pub(super) fn proposed(
    reader: &crate::artifact::access::ArtifactReader,
    context: &HostContext,
    id: ArtifactId,
) -> Option<Result<crate::artifact::AuthorizedValue, RuntimeError>> {
    PURE_DRAFT
        .try_with(|draft| {
            draft
                .borrow()
                .blobs
                .iter()
                .rev()
                .find(|a| a.metadata().artifact_id() == id)
                .map(|a| reader.proposed(context, a))
        })
        .ok()
        .flatten()
}

impl PureDraft {
    fn new(runtime: &Runtime) -> Self {
        Self {
            max_bytes: runtime
                .options
                .max_draft_bytes
                .min(runtime.config.limits.max_document_bytes),
            ..Default::default()
        }
    }

    // Pay for the keys actually probed, without scanning unrelated guard
    // records. Repeated probes conservatively consume the same allowance.
    fn charge_guard(&mut self, id: &str, ceiling: usize) -> Result<(), RuntimeError> {
        let size = id.len().saturating_add(96);
        self.guard_bytes = self.guard_bytes.saturating_add(size);
        if self.guard_bytes > ceiling {
            self.oversize = true;
            return Err(StoreError::Invalid.into());
        }
        self.charge(size)
    }

    fn opens(&self, key: &crate::store::RecordKey) -> bool {
        self.steps.iter().any(|step| {
            step.context.command_id.starts_with("open-scope:")
                && step.writes.iter().any(|w| w.key == *key)
        })
    }

    fn charge(&mut self, bytes: usize) -> Result<(), RuntimeError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.max_bytes {
            self.oversize = true;
            return Err(StoreError::Invalid.into());
        }
        Ok(())
    }

    fn push(&mut self, transition: Transition, limits: &cbor::Limits) -> Result<(), RuntimeError> {
        self.charge(
            transition
                .context
                .command_id
                .len()
                .saturating_add(transition.context.actor.len())
                .saturating_add(transition.context.causation.len())
                .saturating_add(128),
        )?;
        for write in &transition.writes {
            self.charge(
                cbor::encoded_len(&write.payload, limits)?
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

fn scheduling_writes(transition: &Transition) -> Vec<RecordWrite> {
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
        .collect()
}

async fn commit_one(
    runtime: &Runtime,
    lease: &RunLease,
    transition: Transition,
    blobs: Vec<PreparedArtifact>,
) -> Result<(), RuntimeError> {
    let retained = working::install(|_| scheduling_writes(&transition));
    let sequence = working::with(|set| set.sequence).filter(|sequence| *sequence > 0);
    let hint = super::control::earliest(&transition.writes);
    let wake = runtime.boundaries.as_ref().and_then(|tx| {
        use super::ExecutionBoundary::{InputWait, Terminal};
        if transition.next_status.is_some_and(|s| s.is_terminal()) {
            Some((tx, Terminal(lease.run_id().clone())))
        } else if transition.context.command_id.starts_with("wait-open:") {
            Some((tx, InputWait(lease.run_id().clone())))
        } else {
            None
        }
    });
    processing::check()?;
    let receipt = runtime
        .store
        .commit_execution(lease, transition, sequence, blobs, processing::deadline())
        .await?;
    if let Some((tx, boundary)) = wake {
        let _ = tx.try_send(boundary);
    }
    if let Some(retained) = retained {
        working::install(|set| {
            set.committed(receipt.sequence, retained, &runtime.config.limits);
            set.note_deadline(hint);
        });
    }
    Ok(())
}

pub(super) async fn scheduling_record(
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
    if working::with(|set| set.missing_guard(key)) == Some(true) {
        return Err(StoreError::Missing);
    }
    let record = match runtime.store.record(lease.run_id(), key).await {
        Err(StoreError::Missing) => {
            working::with(|set| set.note_missing_guard(key, &runtime.config.limits));
            return Err(StoreError::Missing);
        },
        result => result?,
    };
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
    let root = runtime.store.run_header(lease.run_id()).await?.root_scope == scope.id;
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
