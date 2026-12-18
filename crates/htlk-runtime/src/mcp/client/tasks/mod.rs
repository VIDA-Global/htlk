//! Experimental MCP protocol tasks. These are remote operations, unrelated to
//! workflow graph task syntax. Creation, acceptance and operation results remain
//! distinct; no operation in this module retries a task-creating tools/call.
mod dispatch;
mod inventory;
mod negotiation;
mod result;
mod time;
mod wait;
use super::{McpClientReply, McpClientSession};
use crate::store::McpRemoteTaskAddress;
use htlk_analyzer::{
    McpDescriptorKind, McpMessageKind, validate_mcp_descriptor, validate_mcp_message,
};
use htlk_executable::{
    JsonDocument,
    cbor::{Limits, Map, Value},
    digest::Digest,
};
use std::{collections::BTreeSet, fmt, sync::Arc, time::Duration};
use time::{Timestamp, timestamp};

use crate::mcp::{McpCancellation, McpRequest};

/// The selected protocol's task association metadata key.
pub const MCP_RELATED_TASK: &str = "io.modelcontextprotocol/related-task";

/// Redacted task admission or semantic-validation error. Wire errors and their
/// delivery evidence remain in the accompanying `McpClientReply`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpTaskError {
    /// A durable intent/acceptance/update failed. The original wire reply, if any,
    /// remains available; uncertainty never authorizes another task-creating send.
    Persistence(crate::failure::FailureCode),
    /// The negotiated peer does not support this operation.
    Unsupported,
    /// Invalid local selection, descriptor, parameters or finite bounds.
    InvalidInput,
    /// Invalid task/result shape or task association.
    InvalidResponse,
    /// A task changed identity, creation time, TTL or immutable terminal status,
    /// or its update timestamp moved backwards.
    InvalidTransition,
    /// tasks/result failed as a retrieval RPC, without a proven underlying task
    /// error. Original wire evidence remains in reply; completion stays unknown.
    Retrieval,
    /// Local page, item, byte, request or elapsed-time budget was exhausted.
    Limit,
    /// The granted retention lifetime has elapsed; it is not safe to assume that
    /// the receiver still retains the operation. This does not cancel its work.
    Expired,
    /// Local waiting was cancelled. Explicit remote cancellation is separate.
    Cancelled,
}

impl fmt::Display for McpTaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MCP task: {self:?}")
    }
}

impl std::error::Error for McpTaskError {}

/// One observed RPC, preserving exact bytes, protected remote errors and delivery
/// even when typed admission fails. `Ok(None)` means no typed result was admitted;
/// inspect `reply.result` for the original outcome. For tasks/result, a validated
/// underlying execution error is `Ok(Some(()))`; an unproven retrieval RPC error
/// is `Err(McpTaskError::Retrieval)` and cannot establish operation completion.
#[derive(Debug)]
pub struct McpTaskReply<T> {
    /// Unmodified correlated wire evidence and response-capacity reservation.
    pub reply: McpClientReply,
    /// Typed interpretation; never substitutes task acceptance for a tool result.
    pub value: Result<Option<T>, McpTaskError>,
}

/// Exhaustive task services advertised by the initialized server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McpTaskCapabilities {
    /// Task-augmented tools/call.
    pub tool_call: bool,
    /// Paginated tasks/list.
    pub list: bool,
    /// Explicit tasks/cancel.
    pub cancel: bool,
}

/// Explicit, frozen dispatch choice for a tool descriptor. Optional tools require
/// the host to choose; this API never silently switches between execution modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpToolTaskMode {
    /// Ordinary synchronous tools/call (forbidden for task-required descriptors).
    Inline,
    /// Task-augmented tools/call, with an optional requested retention duration.
    Task {
        /// Requested milliseconds from creation; the receiver may override this.
        ttl_ms: Option<u64>,
    },
}

/// Bounded per-RPC execution and whole-poll/list campaign limits. Effective limits
/// are capped by the initialized session, including bytes, pages and item counts.
#[derive(Clone, Copy, Debug)]
pub struct McpTaskLimits {
    response_bytes: usize,
    timeout_ms: u64,
    requests: usize,
    items: usize,
    total_bytes: usize,
    poll_interval_ms: u64,
}

impl McpTaskLimits {
    /// Checks finite positive resource bounds. `poll_interval_ms` is the fallback
    /// and local minimum; a larger server pollInterval is always respected.
    ///
    /// # Errors
    /// Returns invalid input for zero, overflowing or unrepresentable bounds.
    pub fn new(
        response_bytes: usize,
        timeout_ms: u64,
        requests: usize,
        items: usize,
        total_bytes: usize,
        poll_interval_ms: u64,
    ) -> Result<Self, McpTaskError> {
        if [response_bytes, requests, items, total_bytes]
            .into_iter()
            .any(|n| n == 0 || n > isize::MAX as usize)
            || [timeout_ms, poll_interval_ms].into_iter().any(|ms| {
                ms == 0
                    || ms > i64::MAX as u64
                    || tokio::time::Instant::now()
                        .checked_add(Duration::from_millis(ms))
                        .is_none()
            })
        {
            return Err(McpTaskError::InvalidInput);
        }
        Ok(Self {
            response_bytes,
            timeout_ms,
            requests,
            items,
            total_bytes,
            poll_interval_ms,
        })
    }
}

/// A protocol task's execution state, distinct from delivery of its RPC result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpTaskStatus {
    /// Execution is active.
    Working,
    /// The requestor should open tasks/result to service task-related callbacks.
    InputRequired,
    /// Successful underlying operation.
    Completed,
    /// Underlying protocol error or tool result with isError=true.
    Failed,
    /// Cancellation was accepted; later underlying completion cannot change this.
    Cancelled,
}

impl McpTaskStatus {
    /// Whether further execution-state transitions are prohibited.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Immutable validated observation suitable for protected persistence. Debug
/// omits task IDs, status messages and other server-controlled private strings.
#[derive(Clone)]
pub struct McpTaskState {
    document: JsonDocument,
    id: String,
    status: McpTaskStatus,
    created: Timestamp,
    updated: Timestamp,
    ttl_ms: Option<u64>,
    poll_interval_ms: Option<u64>,
}

impl fmt::Debug for McpTaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpTaskState")
            .field("status", &self.status)
            .field("ttl_ms", &self.ttl_ms)
            .field("poll_interval_ms", &self.poll_interval_ms)
            .finish_non_exhaustive()
    }
}

impl McpTaskState {
    /// Validates the pinned Task schema, RFC3339 timestamps, nonnegative duration
    /// values and update ordering. Extension fields remain in the document.
    ///
    /// # Errors
    /// Returns invalid response shape or lifecycle timestamps.
    pub fn from_document(document: JsonDocument, limits: &Limits) -> Result<Self, McpTaskError> {
        validate_mcp_message(McpMessageKind::Task, &document, limits)
            .map_err(|_| McpTaskError::InvalidResponse)?;
        let fields = map(document.value())?;
        let id = text(fields, "taskId")?.to_owned();
        let status = status(fields)?;
        let (created, updated) = timestamps(fields)?;
        let (ttl_ms, poll_interval_ms) = durations(fields)?;
        Ok(Self {
            document,
            id,
            status,
            created,
            updated,
            ttl_ms,
            poll_interval_ms,
        })
    }

    /// Exact opaque receiver-generated identity. Empty strings remain strings.
    pub fn task_id(&self) -> &str {
        &self.id
    }

    /// Current validated status.
    pub fn status(&self) -> McpTaskStatus {
        self.status
    }

    /// Granted retention duration from creation, or unlimited remote retention.
    pub fn ttl_ms(&self) -> Option<u64> {
        self.ttl_ms
    }

    pub(crate) fn remaining_ttl_ms(&self, now_ms: i64) -> Option<u64> {
        self.ttl_ms.map(|ttl| {
            ((self.created.nanos() / 1_000_000 + i128::from(ttl) - i128::from(now_ms))
                .max(0)
                .min(i128::from(ttl))) as u64
        })
    }

    /// Receiver's minimum suggested polling interval in milliseconds.
    pub fn poll_interval_ms(&self) -> Option<u64> {
        self.poll_interval_ms
    }

    /// Protected complete observation, including timestamps and statusMessage.
    pub fn document(&self) -> &JsonDocument {
        &self.document
    }

    /// Checks a later observation independently of transport and storage. A store
    /// must repeat this check inside its fenced task-update transaction.
    ///
    /// # Errors
    /// Returns changed identity/retention, backwards time or terminal regression.
    pub fn validate_successor(&self, next: &Self) -> Result<(), McpTaskError> {
        if self.id != next.id
            || self.created != next.created
            || self.ttl_ms != next.ttl_ms
            || next.updated < self.updated
            || (self.status.is_terminal() && self.status != next.status)
        {
            return Err(McpTaskError::InvalidTransition);
        }
        Ok(())
    }
}

/// A one-shot dispatch frozen to one descriptor, session epoch and execution mode.
/// Consuming it sends at most one tools/call. Lost acceptance is never recreated.
pub struct McpPreparedToolCall {
    session: McpClientSession,
    descriptor: JsonDocument,
    params: JsonDocument,
    mode: McpToolTaskMode,
    logical_key: Digest,
}

impl fmt::Debug for McpPreparedToolCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpPreparedToolCall")
            .field("epoch", &self.session.epoch())
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// Typed distinction between ordinary output and acceptance of deferred work.
#[derive(Debug)]
pub enum McpToolTaskAcceptance {
    /// The unmodified reply holds an admitted CallToolResult.
    Inline,
    /// A receiver-generated identity; the reply is only CreateTaskResult.
    Accepted(Box<McpRemoteTask>),
}

/// Live authority for one accepted task on one initialized owner/server/epoch.
/// It is deliberately not Clone: observations are serialized and terminal states
/// cannot be overwritten by racing local polling. Durable restoration must be an
/// explicit authorized action using a previously committed identity.
pub struct McpRemoteTask {
    session: McpClientSession,
    state: McpTaskState,
    observed: tokio::time::Instant,
    expires: Option<tokio::time::Instant>,
    result_identity: Option<Digest>,
    result_status: Option<McpTaskStatus>,
    intent_key: Option<Digest>,
    response_limits: Limits,
}

impl fmt::Debug for McpRemoteTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpRemoteTask")
            .field("epoch", &self.session.epoch())
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

fn status(fields: &Map) -> Result<McpTaskStatus, McpTaskError> {
    let status = match text(fields, "status")? {
        "working" => McpTaskStatus::Working,
        "input_required" => McpTaskStatus::InputRequired,
        "completed" => McpTaskStatus::Completed,
        "failed" => McpTaskStatus::Failed,
        "cancelled" => McpTaskStatus::Cancelled,
        _ => return Err(McpTaskError::InvalidResponse),
    };
    Ok(status)
}

fn timestamps(fields: &Map) -> Result<(Timestamp, Timestamp), McpTaskError> {
    let created = timestamp(text(fields, "createdAt")?)?;
    let updated = timestamp(text(fields, "lastUpdatedAt")?)?;
    if updated < created {
        return Err(McpTaskError::InvalidResponse);
    }
    Ok((created, updated))
}

fn durations(fields: &Map) -> Result<(Option<u64>, Option<u64>), McpTaskError> {
    let ttl_ms = match fields.get("ttl") {
        Some(Value::Null) => None,
        Some(Value::Integer(n)) if *n >= 0 => Some(*n as u64),
        _ => return Err(McpTaskError::InvalidResponse),
    };
    let poll_interval_ms = match fields.get("pollInterval") {
        None => None,
        Some(Value::Integer(n)) if *n >= 0 => Some(*n as u64),
        _ => return Err(McpTaskError::InvalidResponse),
    };
    Ok((ttl_ms, poll_interval_ms))
}

impl McpClientSession {
    /// Explicitly attaches an already-authorized, previously persisted task state
    /// to this epoch. Performs no creation or lookup. The embedding host must check
    /// principal, server identity and reconnect authority before calling this.
    ///
    /// `remaining_ttl_ms` must come from the original trusted local retention
    /// deadline, persisted at acceptance, rather than resetting TTL on reconnect.
    /// It is required for finite remote TTLs; it may impose a local limit on an
    /// unlimited remote task as well.
    ///
    /// # Errors
    /// Returns unsupported negotiation, missing finite retention or exhausted TTL.
    pub fn resume_remote_task(
        &self,
        state: McpTaskState,
        remaining_ttl_ms: Option<u64>,
    ) -> Result<McpRemoteTask, McpTaskError> {
        if !self.task_capabilities()?.tool_call {
            return Err(McpTaskError::Unsupported);
        }
        if state.ttl_ms.is_some() && remaining_ttl_ms.is_none() {
            return Err(McpTaskError::InvalidInput);
        }
        let mut task = McpRemoteTask::new(self.clone(), state)?;
        if let Some(remaining) = remaining_ttl_ms {
            let local = tokio::time::Instant::now()
                .checked_add(Duration::from_millis(remaining))
                .ok_or(McpTaskError::InvalidInput)?;
            task.expires = Some(task.expires.map_or(local, |remote| remote.min(local)));
        }
        task.check_retention()?;
        Ok(task)
    }
}

impl McpPreparedToolCall {
    /// Pins a host-selected stable work key across repeated preparation/restart.
    /// Once its durable intent exists it never grants another creating send.
    pub fn with_logical_key(mut self, key: Digest) -> Self {
        self.logical_key = key;
        self
    }

    /// Exact admitted descriptor, for an independently checked durable intent.
    pub fn descriptor(&self) -> &JsonDocument {
        &self.descriptor
    }

    /// Owning principal/server/epoch authority frozen with the dispatch choice.
    pub fn session(&self) -> &McpClientSession {
        &self.session
    }

    /// Frozen complete request parameters, for durable intent/digest recording
    /// before dispatch. Task acceptance must subsequently be persisted separately.
    pub fn params(&self) -> &JsonDocument {
        &self.params
    }

    /// Selected task/inline policy, frozen before effectful dispatch.
    pub fn mode(&self) -> McpToolTaskMode {
        self.mode
    }
}

/// One admitted task inventory page. Debug exposes counts rather than cursors.
pub struct McpTaskPage {
    /// Validated task observations, not tool results.
    pub tasks: Vec<McpTaskState>,
    /// Exact opaque continuation, absent only when the peer reports completion.
    pub next_cursor: Option<String>,
}

/// Bounded inventory and explicit completion disposition. The last wire reply is
/// retained even on malformed pages, remote errors, or interrupted enumeration.
#[derive(Debug)]
pub struct McpTaskInventory {
    /// Independently admitted observations from complete accepted pages.
    pub tasks: Vec<McpTaskState>,
    /// Whether the peer returned a final page within all bounds.
    pub complete: bool,
    /// Local enumeration stop, if any. A wire error is in last_reply instead.
    pub stop: Option<McpTaskError>,
    /// Last unmodified page RPC and its typed admission.
    pub last_reply: Option<McpTaskReply<McpTaskPage>>,
}

impl fmt::Debug for McpTaskPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpTaskPage")
            .field("tasks", &self.tasks.len())
            .field("has_next", &self.next_cursor.is_some())
            .finish()
    }
}

/// Result of bounded polling, preserving the final status or operation RPC.
#[derive(Debug)]
pub enum McpTaskWait {
    /// Final underlying result/error, separate from task acceptance. This also
    /// opens the result stream when input_required is observed.
    Result(McpTaskReply<()>),
    /// Polling stopped on a local/remote/semantic status-RPC failure.
    Observation(McpTaskReply<McpTaskState>),
    /// Local cancellation sent an actual tasks/cancel RPC on an independent token.
    /// Inspect its reply to distinguish confirmed cancellation from uncertainty.
    Cancellation {
        /// Actual tasks/cancel request outcome, including cancellation races.
        reply: Result<McpTaskReply<McpTaskState>, McpTaskError>,
        /// In-flight status/result reply, if cancellation interrupted one. It is
        /// evidence in its own right and is never replaced by cancellation.
        interrupted: Option<Box<McpClientReply>>,
    },
}

impl McpRemoteTask {
    async fn persist(
        &self,
        state: Option<McpTaskState>,
        reply: Option<&McpClientReply>,
    ) -> Result<(), McpTaskError> {
        let (Some(key), Some(persistence)) = (self.intent_key, self.session.persistence()) else {
            return Ok(());
        };
        let final_payload = reply.and_then(|reply| match &reply.result {
            Ok(Ok(document)) => Some((
                false,
                reply
                    .raw_result
                    .clone()
                    .unwrap_or_else(|| document.as_bytes().to_vec()),
            )),
            Ok(Err(error)) => Some((true, error.as_bytes().to_vec())),
            Err(_) => None,
        });
        persistence
            .store
            .update_mcp_remote_task(
                self.session.owner(),
                McpRemoteTaskAddress {
                    session: self
                        .session
                        .durable_identity()
                        .ok_or(McpTaskError::InvalidInput)?,
                    server: self
                        .session
                        .server()
                        .digest(self.session.representation_limits())
                        .map_err(|_| McpTaskError::InvalidInput)?,
                    key,
                },
                state,
                final_payload,
                persistence
                    .clock
                    .now_ms()
                    .map_err(|e| McpTaskError::Persistence(e.code()))?,
            )
            .await
            .map_err(|e| McpTaskError::Persistence(e.code()))
    }

    fn new(session: McpClientSession, state: McpTaskState) -> Result<Self, McpTaskError> {
        let observed = tokio::time::Instant::now();
        let expires = retention_deadline(&state, observed)?;
        let response_limits = session.representation_limits().clone();
        Ok(Self {
            session,
            state,
            observed,
            expires,
            result_identity: None,
            result_status: None,
            intent_key: None,
            response_limits,
        })
    }

    /// Current immutable observation for protected persistence or presentation.
    pub fn state(&self) -> &McpTaskState {
        &self.state
    }

    /// Exact session authority, including owner, compound server and epoch.
    pub fn session(&self) -> &McpClientSession {
        &self.session
    }

    fn check_retention(&self) -> Result<(), McpTaskError> {
        if self
            .expires
            .is_some_and(|at| at <= tokio::time::Instant::now())
        {
            return Err(McpTaskError::Expired);
        }
        Ok(())
    }

    fn operation_limits(&self, limits: McpTaskLimits) -> Result<McpTaskLimits, McpTaskError> {
        self.check_retention()?;
        match self.expires {
            None => Ok(limits),
            Some(end) => remaining(limits, end).map_err(|_| McpTaskError::Expired),
        }
    }

    fn params(&self) -> Result<Value, McpTaskError> {
        // taskId is the source of truth; never add related-task to these RPCs.
        object(vec![("taskId".into(), Value::Text(self.state.id.clone()))])
    }

    fn observe(
        &mut self,
        document: &JsonDocument,
        cancel: bool,
    ) -> Result<McpTaskState, McpTaskError> {
        let next =
            McpTaskState::from_document(document.clone(), self.session.representation_limits())?;
        self.state.validate_successor(&next)?;
        if self
            .result_status
            .is_some_and(|status| status != next.status)
        {
            return Err(McpTaskError::InvalidTransition);
        }
        if cancel && next.status != McpTaskStatus::Cancelled {
            return Err(McpTaskError::InvalidTransition);
        }
        self.observed = tokio::time::Instant::now();
        self.state = next.clone();
        Ok(next)
    }

    /// Makes one tasks/get request and independently checks lifecycle invariants.
    /// Manual get does not sleep; use poll/wait to respect pollInterval.
    pub async fn get(
        &mut self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskReply<McpTaskState>, McpTaskError> {
        let limits = self.operation_limits(limits)?;
        let reply = rpc(
            &self.session,
            "tasks/get",
            self.params()?,
            limits,
            cancellation,
            &self.response_limits,
        )
        .await?;
        let mut value = success(&reply)
            .map(|doc| self.observe(doc, false))
            .transpose();
        if let Ok(Some(state)) = &value
            && let Err(error) = self.persist(Some(state.clone()), None).await
        {
            value = Err(error)
        }
        Ok(McpTaskReply { reply, value })
    }

    /// Waits for the larger local/server poll interval, bounded by TTL and the
    /// absolute campaign timeout, then performs one status request. No optional
    /// notification can reset these bounds or supply completion authority.
    pub async fn poll(
        &mut self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskReply<McpTaskState>, McpTaskError> {
        self.check_retention()?;
        let end = deadline(&self.session, limits);
        let delay = limits
            .poll_interval_ms
            .max(self.state.poll_interval_ms.unwrap_or(0));
        let next = self
            .observed
            .checked_add(Duration::from_millis(delay))
            .ok_or(McpTaskError::Limit)?;
        let stop = self.expires.map_or(end, |expiry| expiry.min(end));
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(McpTaskError::Cancelled),
            _ = tokio::time::sleep_until(next.min(stop)) => {}
        }
        self.check_retention()?;
        self.get(remaining(limits, end)?, cancellation).await
    }

    /// Explicit remote cancellation, never just notifications/cancelled for the
    /// originating RPC. Terminal cancellation attempts are sent to the receiver,
    /// which must reject them with -32602; original errors remain inspectable.
    pub async fn cancel(
        &mut self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskReply<McpTaskState>, McpTaskError> {
        if !self.session.task_capabilities()?.cancel {
            return Err(McpTaskError::Unsupported);
        }
        let limits = self.operation_limits(limits)?;
        let reply = rpc(
            &self.session,
            "tasks/cancel",
            self.params()?,
            limits,
            cancellation,
            &self.response_limits,
        )
        .await?;
        let mut value = success(&reply)
            .map(|doc| self.observe(doc, true))
            .transpose();
        if let Ok(Some(state)) = &value
            && let Err(error) = self.persist(Some(state.clone()), None).await
        {
            value = Err(error)
        }
        Ok(McpTaskReply { reply, value })
    }
}

/// Parses task association without granting authority to an arbitrary server ID.
/// Callback admission must resolve the result against its retained, fenced task
/// registry and preserve owner/server/epoch/origin; unknown IDs confer no origin.
///
/// # Errors
/// Returns malformed _meta/related-task objects or non-string task IDs.
pub fn mcp_related_task_id(value: &Value) -> Result<Option<&str>, McpTaskError> {
    let fields = map(value)?;
    let Some(meta) = fields.get("_meta") else {
        return Ok(None);
    };
    let Some(related) = map(meta)?.get(MCP_RELATED_TASK) else {
        return Ok(None);
    };
    Ok(Some(text(map(related)?, "taskId")?))
}

fn map(value: &Value) -> Result<&Map, McpTaskError> {
    match value {
        Value::Map(map) => Ok(map),
        _ => Err(McpTaskError::InvalidResponse),
    }
}

fn text<'a>(map: &'a Map, key: &str) -> Result<&'a str, McpTaskError> {
    match map.get(key) {
        Some(Value::Text(s)) => Ok(s),
        _ => Err(McpTaskError::InvalidResponse),
    }
}

fn object(entries: Vec<(String, Value)>) -> Result<Value, McpTaskError> {
    Map::try_from_entries(entries)
        .map(Value::Map)
        .map_err(|_| McpTaskError::InvalidInput)
}

fn state(value: &Value, limits: &Limits) -> Result<McpTaskState, McpTaskError> {
    McpTaskState::from_document(
        JsonDocument::from_value(value, limits).map_err(|_| McpTaskError::InvalidResponse)?,
        limits,
    )
}

fn success(reply: &McpClientReply) -> Option<&JsonDocument> {
    match &reply.result {
        Ok(Ok(document)) => Some(document),
        _ => None,
    }
}

fn reply_bytes(reply: &McpClientReply) -> usize {
    match &reply.result {
        Ok(Ok(doc)) => reply
            .raw_result
            .as_ref()
            .map_or(doc.as_bytes().len(), Vec::len),
        Ok(Err(error)) => error.as_bytes().len(),
        Err(_) => 0,
    }
}

fn deadline(session: &McpClientSession, limits: McpTaskLimits) -> tokio::time::Instant {
    tokio::time::Instant::now()
        + Duration::from_millis(limits.timeout_ms.min(session.client_limits().timeout_ms))
}

fn remaining(
    mut limits: McpTaskLimits,
    end: tokio::time::Instant,
) -> Result<McpTaskLimits, McpTaskError> {
    let left = end
        .saturating_duration_since(tokio::time::Instant::now())
        .as_millis();
    if left == 0 {
        return Err(McpTaskError::Limit);
    }
    limits.timeout_ms = limits.timeout_ms.min(left as u64);
    Ok(limits)
}

async fn rpc(
    session: &McpClientSession,
    method: &str,
    params: Value,
    limits: McpTaskLimits,
    cancellation: Arc<McpCancellation>,
    response_limits: &Limits,
) -> Result<McpClientReply, McpTaskError> {
    let params = JsonDocument::from_value(&params, session.representation_limits())
        .map_err(|_| McpTaskError::InvalidInput)?;
    let configured = session.client_limits();
    Ok(session
        .invoke(McpRequest {
            response_limits: response_limits.clone(),
            cancellation,
            cancellation_grace_ms: configured.cancellation_grace_ms.min(limits.timeout_ms),
            method: method.into(),
            params: params.value().clone(),
            timeout_ms: limits.timeout_ms.min(configured.timeout_ms),
            max_response_bytes: limits
                .response_bytes
                .min(limits.total_bytes)
                .min(configured.frame_bytes),
            idempotency_key: None,
        })
        .await)
}

fn retention_deadline(
    state: &McpTaskState,
    now: tokio::time::Instant,
) -> Result<Option<tokio::time::Instant>, McpTaskError> {
    let Some(ttl) = state.ttl_ms else {
        return Ok(None);
    };
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| McpTaskError::InvalidResponse)?
        .as_nanos() as i128;
    let remaining = (state.created.nanos() + i128::from(ttl) * 1_000_000 - wall).max(0);
    // A server clock in the future cannot extend the granted duration locally.
    let nanos = remaining.min(i128::from(ttl) * 1_000_000);
    let duration = Duration::new(
        (nanos / 1_000_000_000) as u64,
        (nanos % 1_000_000_000) as u32,
    );
    Ok(Some(
        now.checked_add(duration)
            .ok_or(McpTaskError::InvalidResponse)?,
    ))
}
