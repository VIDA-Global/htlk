//! Durable receiver tasks share the interaction's owner and epoch authority.
mod admission;
mod cancellation;
mod control;
mod lifecycle;
mod records;
#[cfg(all(test, feature = "sqlite"))]
mod tests;
use super::*;
use htlk_executable::cbor::Map;
use lifecycle::{Completion, cancel_interaction, current_task, finish_task};
use records::load_task;

const RELATED_TASK: &str = "io.modelcontextprotocol/related-task";

const MAX_PROTOCOL_TIME: i64 = 253_402_300_799_999;

/// Exact receiver session and compound server identity for a task command.
#[derive(Clone, Copy, Debug)]
pub struct McpReceiverSession {
    /// Durable session epoch.
    pub session: Digest,
    /// Compound server digest.
    pub server: Digest,
}

/// Requested receiver task lifetime and polling policy.
#[derive(Clone, Copy, Debug)]
pub struct McpReceivedTaskTiming {
    /// Retention when no TTL is supplied.
    pub default_ttl_ms: u64,
    /// Upper bound on granted retention.
    pub maximum_ttl_ms: u64,
    /// Suggested polling interval.
    pub poll_interval_ms: u64,
}

impl McpReceivedTaskTiming {
    fn validate(self) -> Result<(), StoreError> {
        let Self {
            default_ttl_ms,
            maximum_ttl_ms,
            poll_interval_ms,
        } = self;
        if default_ttl_ms == 0
            || maximum_ttl_ms < default_ttl_ms
            || maximum_ttl_ms > MAX_PROTOCOL_TIME as u64
            || poll_interval_ms == 0
            || poll_interval_ms > i64::MAX as u64
        {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }
}

/// Frozen receiver retention and admission quotas. Expired rows remain bounded
/// deduplication tombstones; expiration does not authorize recreation or release
/// uncertain work. Result capacity plus a 1 KiB metadata/receipt allowance is
/// reserved at task acceptance; SQLite file/page overhead is not byte-accounted.
#[derive(Clone, Copy, Debug)]
pub struct McpReceivedTaskLimits {
    records: usize,
    active: usize,
    default_ttl_ms: u64,
    maximum_ttl_ms: u64,
    poll_interval_ms: u64,
    result_bytes: usize,
    retained_bytes: usize,
}

impl McpReceivedTaskLimits {
    /// Checks finite quotas, including capacity for at least one full task row.
    /// The store independently caps result representation by its codec limits.
    ///
    /// # Errors
    /// Returns invalid or inconsistent positive bounds.
    pub fn new(
        records: usize,
        active: usize,
        timing: McpReceivedTaskTiming,
        result_bytes: usize,
        retained_bytes: usize,
    ) -> Result<Self, StoreError> {
        Self::with_capacity(
            records,
            active,
            timing,
            result_bytes,
            retained_bytes,
            &StoreOptions::default(),
        )
    }

    /// Validates receiver quotas against deployment-specific row and inventory budgets.
    /// The store rechecks its own row charge at admission.
    ///
    /// # Errors
    /// Rejects empty or inconsistent budgets.
    pub fn with_capacity(
        records: usize,
        active: usize,
        timing: McpReceivedTaskTiming,
        result_bytes: usize,
        retained_bytes: usize,
        options: &StoreOptions,
    ) -> Result<Self, StoreError> {
        let row_bytes = options.task_row_bytes;
        let ceiling = options.received_task_ceiling;
        timing.validate()?;
        let McpReceivedTaskTiming {
            default_ttl_ms,
            maximum_ttl_ms,
            poll_interval_ms,
        } = timing;
        if row_bytes == 0
            || [records, active].into_iter().any(|n| n == 0 || n > ceiling)
            || active > records
            || result_bytes < 256
            || retained_bytes > isize::MAX as usize
            || result_bytes
                .checked_add(row_bytes)
                .is_none_or(|n| n > retained_bytes)
        {
            return Err(StoreError::Invalid);
        }
        Ok(Self {
            records,
            active,
            default_ttl_ms,
            maximum_ttl_ms,
            poll_interval_ms,
            result_bytes,
            retained_bytes,
        })
    }

    /// Maximum retained task identities, including expired terminal tombstones.
    pub fn records(&self) -> usize {
        self.records
    }

    /// Maximum possibly active wrapped operations, including uncertain outcomes.
    pub fn active(&self) -> usize {
        self.active
    }

    /// Default granted retention from creation in milliseconds.
    pub fn default_ttl_ms(&self) -> u64 {
        self.default_ttl_ms
    }

    /// Maximum granted retention from creation in milliseconds.
    pub fn maximum_ttl_ms(&self) -> u64 {
        self.maximum_ttl_ms
    }

    /// Suggested requestor polling interval in milliseconds.
    pub fn poll_interval_ms(&self) -> u64 {
        self.poll_interval_ms
    }

    /// Reserved canonical final-payload bytes for each task.
    pub fn result_bytes(&self) -> usize {
        self.result_bytes
    }
}

/// Persisted protocol state, independent of host-work delivery and accounting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpReceivedTaskStatus {
    /// Accepted and executing, or awaiting its bounded execution worker.
    Working,
    /// The requestor must service a task-related message on a result stream.
    InputRequired,
    /// The original request produced a successful result.
    Completed,
    /// The original request failed or exceeded its execution deadline.
    Failed,
    /// Task cancellation committed; late work cannot change this status.
    Cancelled,
}

impl McpReceivedTaskStatus {
    /// Whether status and final payload are immutable.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Selected-version wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::InputRequired => "input_required",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "working" => Ok(Self::Working),
            "input_required" => Ok(Self::InputRequired),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(StoreError::Corrupt),
        }
    }
}

/// Immutable protected final payload. The original reply bytes remain untouched
/// in the interaction ledger; this is its task-associated protocol projection.
#[derive(Clone)]
pub struct McpReceivedTaskResult {
    is_error: bool,
    payload: JsonDocument,
    source_reply_digest: Option<Digest>,
}

impl fmt::Debug for McpReceivedTaskResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpReceivedTaskResult")
            .field("is_error", &self.is_error)
            .field("bytes", &self.payload.as_bytes().len())
            .finish_non_exhaustive()
    }
}

impl McpReceivedTaskResult {
    /// Whether this is the original operation's JSON-RPC error rather than result.
    pub fn is_error(&self) -> bool {
        self.is_error
    }

    /// Complete protected result/error object with related-task metadata.
    pub fn payload(&self) -> &JsonDocument {
        &self.payload
    }

    /// Original saved reply identity, absent for a task-local cancellation/timeout.
    pub fn source_reply_digest(&self) -> Option<Digest> {
        self.source_reply_digest
    }
}

/// Durable receiver-generated identity and state. Debug excludes protected IDs and
/// payloads. This is not a graph task or authority to execute another interaction.
#[derive(Clone)]
pub struct McpReceivedTask {
    task_id: String,
    interaction_id: Digest,
    session: Digest,
    server: Digest,
    method: String,
    generation: i64,
    created_ms: i64,
    updated_ms: i64,
    expires_ms: i64,
    ttl_ms: u64,
    poll_interval_ms: u64,
    status: McpReceivedTaskStatus,
    revision: i64,
    result_capacity: usize,
    result: Option<McpReceivedTaskResult>,
}

impl fmt::Debug for McpReceivedTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpReceivedTask")
            .field("status", &self.status)
            .field("revision", &self.revision)
            .field("expires_ms", &self.expires_ms)
            .finish_non_exhaustive()
    }
}

impl McpReceivedTask {
    /// Opaque receiver-generated identity; do not derive one from a request ID.
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    /// Existing accounted interaction wrapped by this task.
    pub fn interaction_id(&self) -> Digest {
        self.interaction_id
    }

    /// Creation epoch, distinct from the current authorized retrieval epoch.
    pub fn session(&self) -> Digest {
        self.session
    }

    /// Exact initialized compound server digest.
    pub fn server(&self) -> Digest {
        self.server
    }

    /// Original task-augmented method.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// Task protocol state, not underlying work delivery.
    pub fn status(&self) -> McpReceivedTaskStatus {
        self.status
    }

    /// Trusted absolute retention boundary; expiry does not imply work stopped.
    pub fn expires_ms(&self) -> i64 {
        self.expires_ms
    }

    /// Granted retention duration in milliseconds.
    pub fn ttl_ms(&self) -> u64 {
        self.ttl_ms
    }

    /// Stable final payload, present only in a terminal task state.
    pub fn result(&self) -> Option<&McpReceivedTaskResult> {
        self.result.as_ref()
    }

    /// Current Task object, with RFC3339 UTC timestamps and actual finite TTL.
    ///
    /// # Errors
    /// Returns bounded representation failure.
    pub fn protocol_task(&self, limits: &Limits) -> Result<JsonDocument, StoreError> {
        task_document(self, self.status, self.updated_ms, limits)
    }

    /// Stable initial CreateTaskResult. Redelivery after completion still returns
    /// the original working acceptance, never a second acceptance or final result.
    ///
    /// # Errors
    /// Returns bounded representation failure.
    pub fn acceptance(&self, limits: &Limits) -> Result<JsonDocument, StoreError> {
        let task = task_document(
            self,
            McpReceivedTaskStatus::Working,
            self.created_ms,
            limits,
        )?;
        let acceptance = document(vec![("task".into(), task.value().clone())], limits)?;
        related_payload(acceptance.value(), &self.task_id, limits)
    }
}

/// One bounded inventory page. The cursor identifies the last scanned row even
/// when the embedding host filters that row by current disclosure authorization.
pub struct McpReceivedTaskPage {
    /// Nonexpired observations in this owner/server/generation scope.
    pub tasks: Vec<McpReceivedTask>,
    /// Opaque server cursor, absent only on the final page.
    pub next_cursor: Option<String>,
}

impl fmt::Debug for McpReceivedTaskPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpReceivedTaskPage")
            .field("tasks", &self.tasks.len())
            .field("has_next", &self.next_cursor.is_some())
            .finish()
    }
}

impl SqliteStore {
    async fn receiver_write<T: Send + 'static>(
        &self,
        owner: &McpOwner,
        source: McpReceiverSession,
        now_ms: i64,
        apply: impl FnOnce(Receiver<'_>) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let row_bytes = self.options.task_row_bytes;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                task_session(&tx, &owner, source.session, source.server)?;
                let result = apply(Receiver {
                    row_bytes,
                    tx: &tx,
                    owner,
                    source,
                    now,
                    limits: &limits,
                })?;
                tx.commit()?;
                Ok(result)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}

struct Receiver<'a> {
    row_bytes: usize,
    tx: &'a Db,
    owner: McpOwner,
    source: McpReceiverSession,
    now: i64,
    limits: &'a Limits,
}

impl Receiver<'_> {
    fn current(&self, id: &str) -> Result<McpReceivedTask, StoreError> {
        current_task(
            self.tx,
            &self.owner,
            self.source.server,
            id,
            self.now,
            self.limits,
        )
    }

    fn load(&self, id: &str) -> Result<McpReceivedTask, StoreError> {
        load_task(self.tx, &self.owner, self.source.server, id, self.limits)?
            .ok_or(StoreError::Corrupt)
    }
}

fn task_session(
    db: &Db,
    owner: &McpOwner,
    session: Digest,
    server: Digest,
) -> Result<(), StoreError> {
    session_authority(db, owner, session, true)?;
    let actual: String = db.query_row(
        "SELECT server_digest FROM mcp_epochs WHERE session_id=?1",
        [session.to_string()],
        |r| r.get(0),
    )?;
    if actual != server.to_string() {
        return Err(StoreError::Fenced);
    }
    Ok(())
}

fn document(entries: Vec<(String, Value)>, limits: &Limits) -> Result<JsonDocument, StoreError> {
    JsonDocument::from_value(&Value::Map(Map::try_from_entries(entries)?), limits)
        .map_err(StoreError::invalid)
}

fn related_payload(
    value: &Value,
    task_id: &str,
    limits: &Limits,
) -> Result<JsonDocument, StoreError> {
    let fields = map(value)?;
    let mut entries: Vec<_> = fields
        .iter()
        .filter(|(key, _)| *key != "_meta")
        .map(|(key, value)| (key.into(), value.clone()))
        .collect();
    let mut meta: Vec<_> = match fields.get("_meta") {
        None => vec![],
        Some(value) => map(value)?
            .iter()
            .filter(|(key, _)| *key != RELATED_TASK)
            .map(|(key, value)| (key.into(), value.clone()))
            .collect(),
    };
    meta.push((
        RELATED_TASK.into(),
        Value::Map(Map::try_from_entries([(
            "taskId".into(),
            Value::Text(task_id.into()),
        )])?),
    ));
    entries.push(("_meta".into(), Value::Map(Map::try_from_entries(meta)?)));
    document(entries, limits)
}

fn task_error(
    task: &str,
    code: i64,
    message: &str,
    limits: &Limits,
) -> Result<JsonDocument, StoreError> {
    related_payload(
        document(
            vec![
                ("code".into(), Value::Integer(code)),
                ("message".into(), Value::Text(message.into())),
            ],
            limits,
        )?
        .value(),
        task,
        limits,
    )
}

fn task_document(
    task: &McpReceivedTask,
    status: McpReceivedTaskStatus,
    updated: i64,
    limits: &Limits,
) -> Result<JsonDocument, StoreError> {
    document(
        vec![
            ("taskId".into(), Value::Text(task.task_id.clone())),
            ("status".into(), Value::Text(status.as_str().into())),
            (
                "createdAt".into(),
                Value::Text(protocol_time(task.created_ms)?),
            ),
            ("lastUpdatedAt".into(), Value::Text(protocol_time(updated)?)),
            ("ttl".into(), Value::Integer(task.ttl_ms as i64)),
            (
                "pollInterval".into(),
                Value::Integer(task.poll_interval_ms as i64),
            ),
        ],
        limits,
    )
}

fn protocol_time(ms: i64) -> Result<String, StoreError> {
    if !(0..=MAX_PROTOCOL_TIME).contains(&ms) {
        return Err(StoreError::Invalid);
    }
    let seconds = ms / 1000;
    let z = seconds / 86400 + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp
        + if mp < 10 {
            3
        } else {
            -9
        };
    let year = year + i64::from(month <= 2);
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        seconds % 86400 / 3600,
        seconds % 3600 / 60,
        seconds % 60,
        ms % 1000
    ))
}
