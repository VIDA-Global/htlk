//! Authorized observations derived from authoritative checkpoints.
use super::model::*;
use crate::{
    Authorization, HostContext, Runtime, RuntimeError,
    failure::{FailureCause, FailureCode, RuntimeFailure},
    identity::{AttemptId, InvocationId, RunId, ScopeInstanceId, WaitId},
    records::{InputManifest, RunStatus, SecurityLabels},
    store::{JournalEvent, RecordFamily, RecordKey, RunHeader, StoredRecord},
};
use htlk_executable::{
    CanonicalDocument, ExecutionLimits, JsonPointer, Operation,
    cbor::{self, Value},
    digest::Digest,
};
mod attempts;
mod history;
mod node;
mod run;
mod waits;
use waits::{wait_records, wait_view};

fn parsed<T: std::str::FromStr>(v: &Value, name: &str) -> Result<T, RuntimeError> {
    string(v, name)?.parse().map_err(RuntimeError::invariant)
}

fn optional_id<T: std::str::FromStr>(v: &Value, name: &str) -> Result<Option<T>, RuntimeError> {
    optional_text(v, name)?
        .map(|s| s.parse().map_err(RuntimeError::invariant))
        .transpose()
}

fn iteration(v: &Value) -> Result<Option<u64>, RuntimeError> {
    optional_number(v, "iteration")?
        .map(|n| u64::try_from(n).map_err(RuntimeError::invariant))
        .transpose()
}

fn unsigned(v: &Value, name: &str) -> Result<u64, RuntimeError> {
    u64::try_from(number(v, name)?).map_err(RuntimeError::invariant)
}

fn decisions(records: Vec<StoredRecord>) -> Vec<DecisionView> {
    records
        .into_iter()
        .map(|r| DecisionView {
            id: r.key.id,
            decision: r.payload,
        })
        .collect()
}

/// Host-visible typed input/approval request; evidence bytes require separate access.
#[derive(Clone, Debug)]
pub struct WaitView {
    /// Stable owning invocation, unchanged through scope mounting.
    pub invocation_id: InvocationId,
    /// Original runtime scope instance.
    pub scope_instance_id: ScopeInstanceId,
    /// Input generation zero or exact-action approval generation.
    pub generation: u64,
    /// Trusted input-reply routing policy frozen when the request opened.
    pub authorization_policy: Option<Value>,
    /// Exact approval request identity, if this is an approval wait.
    pub request_digest: Option<Digest>,
    /// Protected exact-action request metadata, after authorization.
    pub approval_request: Option<Value>,
    /// Stable addressed request.
    pub wait_id: WaitId,
    /// Input or approval purpose.
    pub purpose: String,
    /// Host routing topic.
    pub topic: String,
    /// Request artifact, separately authorized on read.
    pub request_artifact_id: Option<crate::identity::ArtifactId>,
    /// Absolute deadline.
    pub expires_at: i64,
    /// Open/terminal disposition.
    pub state: String,
}

/// Authorized root outcome at a single journal sequence. This exposes
/// neither decision history nor permission to fetch any artifact.
#[derive(Clone, Debug)]
pub struct OutcomeView {
    /// Identity, sequence, ownership and execution status.
    pub header: RunHeader,
    /// Conservative protection of the complete run.
    pub labels: SecurityLabels,
    /// The committed root outputs of a successful execution only.
    pub outputs: Option<Value>,
    /// The root failure as recorded by the engine.
    pub failure: Option<RuntimeFailure>,
}

/// Durable run observation with derived blocked status.
#[derive(Clone, Debug)]
pub struct RunView {
    /// Protected contract and destination-validation evidence.
    pub diagnostics: Vec<DecisionView>,
    /// Persisted run-wide guard choices and protected causes.
    pub guards: Vec<DecisionView>,
    /// Node/public-output/loop-next binding decisions.
    pub bindings: Vec<DecisionView>,
    /// Fixed graph-visible root error, independent of viewer-specific source data.
    pub failure: Option<RuntimeFailure>,
    /// Conservative protection of this complete observation.
    pub labels: SecurityLabels,
    /// Runtime instance hierarchy, including preserved roots and loop iterations.
    pub scopes: Vec<ScopeView>,
    /// Active graph/root/ownership and terminal result.
    pub header: RunHeader,
    /// Running with only external prerequisites.
    pub blocked: bool,
    /// Active invocation reasons.
    pub reasons: Vec<String>,
    /// Frozen root input manifest.
    pub inputs: Value,
    /// Committed boundary only.
    pub outputs: Option<Value>,
    /// Open authorized requests.
    pub waits: Vec<WaitView>,
    /// Authoritative aggregate usage.
    pub usage: Value,
    /// Additive installation history.
    pub extensions: Vec<Value>,
}

/// Node occurrence observation. Returned IDs grant no value access.
#[derive(Clone, Debug)]
pub struct NodeView {
    /// Durable client interactions attributed to this invocation. Values require
    /// the separately authorized MCP interaction inspection API.
    pub client_interactions: Vec<Digest>,
    /// Protected contract and destination-validation evidence for this occurrence.
    pub diagnostics: Vec<DecisionView>,
    /// Owning runtime instance and original local name.
    pub scope_instance_id: ScopeInstanceId,
    /// Original source-local occurrence name.
    pub local_id: String,
    /// Canonical node definition location in its origin executable.
    pub canonical_path: JsonPointer,
    /// Protected complete frozen input checkpoint, if admitted.
    pub input_manifest: Option<InputManifest>,
    /// Conservative value/control/evidence protection.
    pub labels: SecurityLabels,
    /// Effective admitted ceilings and original absolute deadline.
    pub limits: Option<ExecutionLimits>,
    /// Absolute authoritative admission deadline.
    pub deadline_ms: Option<i64>,
    /// Mounted/ordinary/current-iteration scope, if opened.
    pub child_scope: Option<ScopeInstanceId>,
    /// Current zero-based loop iteration, if any.
    pub iteration: Option<u64>,
    /// Committed next manifest for loop feedback, if any.
    pub next: Option<Value>,
    /// Current iteration's carried manifest, if any.
    pub carried: Option<Value>,
    /// Persisted candidate/node guard evidence, after protection checks.
    pub guards: Vec<DecisionView>,
    /// Frozen input binding choices, including source/guard failures.
    pub bindings: Vec<DecisionView>,
    /// Delivery-aware attempt metadata; raw unvalidated values are not exposed.
    pub attempts: Vec<AttemptView>,
    /// Immutable input/approval request history for this invocation.
    pub waits: Vec<WaitView>,
    /// Actual protected dependency/outcome links retained by the reducer.
    pub causes: Vec<FailureCause>,
    /// Runtime occurrence identity.
    pub invocation_id: InvocationId,
    /// Complete immutable node record identity.
    pub definition_digest: Digest,
    /// Origin executable preserved through extension.
    pub origin_executable: Digest,
    /// Terminal/active/pending status.
    pub status: String,
    /// Active reason if any.
    pub reason: Option<String>,
    /// Frozen inputs if admitted.
    pub inputs: Option<Value>,
    /// Recorded input hash if admitted.
    pub input_hash: Option<Digest>,
    /// Accepted outputs only.
    pub outputs: Option<Value>,
    /// Stored graph-visible failure.
    pub failure: Option<RuntimeFailure>,
}

/// Immutable public graph definitions and admitted use hierarchy.
pub struct GraphView {
    /// Native admission is currently available, independently of historical display.
    pub native_available: bool,
    /// Bounded authorized source metadata page.
    pub sources: crate::source::SourcePage,
    /// Semantic registration identity.
    pub fingerprint: Digest,
    /// Canonical portable graph document.
    pub document: CanonicalDocument,
    /// Root/task/loop analysis use locations.
    pub scope_uses: Vec<htlk_analyzer::ScopeUse>,
}

/// Protected runtime scope-instance metadata; returned artifact IDs grant no access.
#[derive(Clone, Debug)]
pub struct ScopeView {
    /// Stable scope instance identity.
    pub scope_instance_id: ScopeInstanceId,
    /// Original executable defining this scope's semantics.
    pub origin_executable: Digest,
    /// Original reusable definition digest.
    pub definition_digest: Digest,
    /// Original analysis use site, even after mounting.
    pub scope_use: htlk_analyzer::ScopeUse,
    /// Current containing invocation, if any.
    pub parent_invocation: Option<InvocationId>,
    /// Pending/active/terminal state.
    pub status: String,
    /// Absolute deadline, excluding unadmitted pending scopes.
    pub deadline_ms: Option<i64>,
    /// Loop body iteration index, if any.
    pub iteration: Option<u64>,
    /// Fixed stored failure, if any.
    pub failure: Option<RuntimeFailure>,
}

/// One protected guard/binding decision. Values contain metadata, not raw artifacts.
#[derive(Clone, Debug)]
pub struct DecisionView {
    /// Stable private decision ID.
    pub id: String,
    /// Canonical persisted decision/protection/causal evidence.
    pub decision: Value,
}

/// An attempt's observable durable facts, separate from invocation lifecycle.
#[derive(Clone, Debug)]
pub struct AttemptView {
    /// Recorded local retry/failure decision, or accepted current proposal.
    pub validation: Option<String>,
    /// Stable one-based attempt identity.
    pub attempt_id: AttemptId,
    /// One-based count within its invocation.
    pub number: u64,
    /// Prepared/possibly_sent/response_recorded checkpoint.
    pub dispatch_state: String,
    /// Adapter delivery evidence, when a proposal is recorded.
    pub delivery: Option<crate::mcp::McpDelivery>,
    /// Fixed operational classification, if present.
    pub failure_code: Option<FailureCode>,
    /// Exact pinned method.
    pub method: String,
    /// Ownership fence recorded at preparation/dispatch.
    pub owner_fence: i64,
    /// Finite attempt bound in milliseconds.
    pub timeout_ms: u64,
    /// Trusted policy version at dispatch, if sent.
    pub policy_version: Option<String>,
    /// Trusted replay permission recorded with intent.
    pub replay_authorized: Option<bool>,
}

/// Bounded audit event summary, without raw arguments, responses or private values.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    /// Strict per-run journal order.
    pub sequence: i64,
    /// Closed private event schema.
    pub event: JournalEvent,
    /// Authenticated/trusted writer attribution.
    pub actor: String,
    /// Persisted coordinator timestamp.
    pub timestamp_ms: i64,
    /// Fixed causal operation identity.
    pub causation: String,
    /// Changed authoritative record keys only.
    pub changed_records: Vec<RecordKey>,
}

/// One authorized history page, bounded by the store's journal byte/row allowance.
#[derive(Clone, Debug)]
pub struct HistoryPage {
    /// Committed event summaries.
    pub entries: Vec<HistoryEntry>,
    /// Exclusive sequence cursor; None ends this pass.
    pub next: Option<i64>,
}

impl Runtime {
    /// Inspects canonical graph definitions, profiles and admitted hierarchy.
    ///
    /// # Errors
    /// Returns authorization, integrity or native admission failures.
    pub async fn inspect_graph(
        &self,
        context: &HostContext,
        fingerprint: Digest,
    ) -> Result<GraphView, RuntimeError> {
        self.policy
            .authorize(context, Authorization::InspectGraph { fingerprint })?;
        let document = self.source_document(fingerprint).await?;
        let mut scope_uses = vec![htlk_analyzer::ScopeUse::Root];
        for (digest, scope) in &document.fields().scopes {
            for node in &scope.fields().nodes {
                if matches!(
                    node.fields().operation,
                    Operation::Scope(_) | Operation::Loop { .. }
                ) {
                    scope_uses.push(htlk_analyzer::ScopeUse::Node {
                        scope: *digest,
                        node: node.id().clone(),
                    });
                }
            }
        }
        Ok(GraphView {
            native_available: self.admitted(fingerprint).await.is_ok(),
            sources: self
                .inspect_sources(
                    context,
                    fingerprint,
                    None,
                    self.store.config().max_page_size,
                )
                .await?,
            fingerprint,
            document: std::sync::Arc::unwrap_or_clone(document),
            scope_uses,
        })
    }
}

fn optional_text(value: &Value, name: &str) -> Result<Option<String>, RuntimeError> {
    match map(value)?.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(text(value)?.into())),
    }
}

fn optional_number(value: &Value, name: &str) -> Result<Option<i64>, RuntimeError> {
    match map(value)?.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Integer(n)) => Ok(Some(*n)),
        _ => Err(err()),
    }
}

fn optional_limits(
    value: &Value,
    limits: &cbor::Limits,
) -> Result<Option<ExecutionLimits>, RuntimeError> {
    match map(value)?.get("effective_limits") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(
            ExecutionLimits::from_value(value, limits).map_err(RuntimeError::invariant)?,
        )),
    }
}

fn optional_failure(
    value: &Value,
    limits: &cbor::Limits,
) -> Result<Option<RuntimeFailure>, RuntimeError> {
    match map(value)?.get("failure") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(
            RuntimeFailure::from_value(value, limits).map_err(RuntimeError::invariant)?,
        )),
    }
}

async fn all(
    runtime: &Runtime,
    run: &RunId,
    family: RecordFamily,
) -> Result<Vec<StoredRecord>, RuntimeError> {
    let mut rows = Vec::new();
    let mut budget =
        htlk_executable::record_accounting::RecordAccounting::new(&runtime.config.limits)?;
    let mut cursor = None;
    loop {
        let page = runtime
            .store
            .records(
                run,
                family,
                cursor.as_deref(),
                runtime.store.config().max_page_size,
            )
            .await?;
        if page.is_empty() {
            break;
        }
        cursor = page.last().map(|r| r.key.id.clone());
        for row in page {
            budget
                .value(&row.payload, 1)
                .map_err(RuntimeError::invalid_input)?;
            rows.push(row);
        }
    }
    Ok(rows)
}
