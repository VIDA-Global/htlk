//! Trusted transactional coordination infrastructure. This is a storage boundary for
//! coordinators, not an authenticated host API. It exposes no raw SQL connection.
//! Database transactions, not actor mailboxes, establish fenced run authority.

pub(crate) mod db;
pub(crate) mod worker;
use crate::{
    failure::FailureCode,
    identity::{RunId, ScopeInstanceId},
    records::RunStatus,
};
use db as rusqlite;
use db::{OptionalExtension, TransactionBehavior, params};
use htlk_executable::{
    cbor::{self, Limits, Value},
    digest::Digest,
};
use std::{fmt, path::Path, time::Duration};
use worker::{Connection, Error as WorkerError};

mod ownership;
mod ranges;
mod schema;
const SCHEMA_VERSION: i64 = 20;
// Both outbox schemas encode one pending bit per decision, with span <= 8.
pub(crate) const MAX_OUTBOX_SPAN: usize = 8;
const APPLICATION_ID: i64 = 0x48544c4b;
const SCHEMA: &str = concat!(
    include_str!("inspection/keys.sql"),
    include_str!("inspection/legacy.sql"),
    include_str!("../store.sql")
);
const SPLIT_SCHEMA: &str = concat!(
    include_str!("inspection/split_keys.sql"),
    include_str!("inspection/ordinals.sql"),
    include_str!("inspection/legacy.sql"),
    include_str!("../store.sql")
);
const REGISTRATION_SCHEMA: &str = include_str!("../store_registration.sql");
const ARTIFACT_SCHEMA: &str = include_str!("../store_artifacts.sql");
const RUN_SCHEMA: &str = include_str!("../store_runs.sql");
const LATE_SCHEMA: &str = include_str!("../store_late.sql");
const MCP_SCHEMA: &str = include_str!("mcp/schema.sql");
const MCP_URL_SCHEMA: &str = include_str!("mcp/url/schema.sql");
const MCP_SUBSCRIPTIONS_SCHEMA: &str = include_str!("mcp/subscriptions/schema.sql");
const MCP_TASKS_SCHEMA: &str = include_str!("mcp/tasks/schema.sql");
const MCP_REMOTE_TASKS_SCHEMA: &str = include_str!("mcp/remote/schema.sql");
mod inspection;
pub(crate) use inspection::ProjectionBatch;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub(crate) use inspection::flush_projection;
pub use inspection::{
    HistoricalRecord, InspectionArtifactState, InspectionChange, InspectionRunFilter,
    InspectionRunPage, InspectionSnapshot, StorePosition,
};
mod mcp;
pub use mcp::{
    McpInteractionIngress, McpJournalFact, McpLateEvidence, McpLateReply, McpOwnerUsage,
    McpReceivedTask, McpReceivedTaskLimits, McpReceivedTaskPage, McpReceivedTaskResult,
    McpReceivedTaskStatus, McpReceivedTaskTiming, McpReceiverSession, McpRemoteTaskAddress,
    McpRemoteTaskIntent, McpRemoteTaskRecord, McpReplySubmission, McpStoredInteraction,
    McpStoredSession, McpStoredSubscription, McpSubscriptionAction, McpSubscriptionClaim,
    McpSubscriptionIntent, McpSubscriptionLimits, McpSubscriptionOperation, McpSubscriptionOutcome,
    McpSubscriptionRestore, McpSubscriptionState, McpUrlCallback, McpUrlFailure, McpUrlSubmission,
    McpWorkClaim, McpWorkState,
};
mod partitions;
mod retention;
pub use partitions::{PartitionPositions, StorePartitions};

mod execution;
pub(crate) use execution::{DeadlineObservation, DeadlineTarget};

pub(crate) mod runs;

mod artifacts;
pub(crate) use artifacts::RecoveryChecks;

mod data;
mod registration;
pub use data::{DataStore, RunSummary};
mod local;
pub use local::ExecutionStore;

mod replay;
mod transitions;
pub use replay::{ReplayState, ReplayedStartReceipt};
pub use transitions::{
    CommitReceipt, JournalEntry, JournalEvent, OutboxNotice, RecordFamily, RecordKey, RecordWrite,
    RootReplacement, StoredRecord, Transition, TransitionContext,
};
pub(crate) use transitions::{GraphResponseCommit, PureBatch};

/// Trusted database settings. SQLite value data and journal payloads are bounded
/// by these codec limits; queue/read page limits are independent and finite.
#[derive(Clone, Debug)]
pub struct StoreConfig {
    /// Complete record/journal byte and depth ceilings.
    pub limits: Limits,
    /// How long a competing SQLite writer may delay an operation. PostgreSQL uses
    /// its separate `PostgresConfig::lock_timeout` setting.
    pub busy_timeout: Duration,
    /// Maximum rows returned by a journal, outbox or inspection read; filtered
    /// inspection run pages also bound the number of candidate headers examined.
    pub max_page_size: usize,
}

/// Store admission, queue and read budgets shared by both backends.
#[derive(Clone, Debug)]
pub struct StoreOptions {
    /// Metadata allowance charged per retained MCP task and task page entry.
    pub task_row_bytes: usize,
    /// Deployment ceiling for received tasks.
    pub received_task_ceiling: usize,
    /// Deployment ceiling for remote task inventories.
    pub remote_task_ceiling: usize,
    /// Deployment ceiling for the SQLite writer wait.
    pub max_busy_timeout: Duration,
    /// Waiting operations per shared connection, excluding the active operation.
    pub queue_capacity: usize,
    /// Deployment page ceiling. Canonical page accounting supports up to 65535 rows.
    pub page_ceiling: usize,
    /// Additional ceiling on selected inspection content.
    pub inspection_content_bytes: usize,
    /// Additional limit on inspection page requests.
    pub inspection_page_size: usize,
    /// Maximum grouped invocation reads, also bounded by the page size.
    pub checkpoint_group_size: usize,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            task_row_bytes: 1024,
            received_task_ceiling: 65_536,
            remote_task_ceiling: 65_536,
            max_busy_timeout: Duration::from_secs(60),
            queue_capacity: 4096,
            page_ceiling: u16::MAX as usize,
            inspection_content_bytes: 64 * 1024 * 1024,
            inspection_page_size: 4096,
            checkpoint_group_size: 16,
        }
    }
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            busy_timeout: Duration::from_secs(5),
            max_page_size: 4096,
        }
    }
}

const DEFAULT_MCP_ANCESTRY: usize = 4096;

/// Per-connection budgets for any SQLite storage role.
#[derive(Clone, Debug)]
pub struct SqliteOptions {
    /// Shared admission and read budgets.
    pub store: StoreOptions,
    /// Prepared statements retained across transactions. Zero disables reuse.
    pub statement_cache_capacity: usize,
    /// Invocation/scope pairs per MCP ancestry walk, including the originating
    /// invocation. Zero rejects work requiring an ancestry walk.
    pub max_mcp_ancestry: usize,
}

impl From<StoreOptions> for SqliteOptions {
    fn from(store: StoreOptions) -> Self {
        Self {
            store,
            statement_cache_capacity: 256,
            max_mcp_ancestry: DEFAULT_MCP_ANCESTRY,
        }
    }
}

impl Default for SqliteOptions {
    fn default() -> Self {
        StoreOptions::default().into()
    }
}

/// Cloneable asynchronous storage handle. Clones share a connection worker;
/// independently opened handles arbitrate authority through database transactions.
#[derive(Clone)]
pub struct Store {
    pub(crate) binding: Option<local::Binding>,
    pub(crate) connection: Connection,
    pub(crate) config: StoreConfig,
    pub(crate) options: StoreOptions,
    pub(crate) run_ids: std::sync::Arc<tokio::sync::Mutex<Option<runs::RunIdBlock>>>,
    pub(crate) documents: crate::inspection::InspectionDocuments,
}

/// Compatibility name for the store's SQLite constructors.
///
/// Existing hosts can keep using `SqliteStore::open` and `SqliteStore::in_memory`.
/// Runtime consumers use [`Store`] without coupling execution to a database driver.
pub type SqliteStore = Store;

/// Advisory counters for successful, row-changing storage operations on one
/// connection. Read transactions and operations reporting an error are excluded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreWriteMetrics {
    /// Acknowledged worker calls that affected one or more rows. A call may
    /// contain multiple logical transitions.
    pub operations: u64,
    /// Driver-reported affected rows in those calls. Trigger and savepoint
    /// accounting can vary by backend; this is not a count of disk writes.
    pub rows: u64,
}

/// Client-observed totals for acknowledged PostgreSQL inspection publications.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorePublicationMetrics {
    /// Physical commits that published a historical position.
    pub commits: u64,
    /// Time for the lock-acquisition query, including its round trip.
    pub acquire_ns: u64,
    /// Time from the lock query returning through the guarded commit response.
    pub hold_ns: u64,
    /// Projection SQL calls, including lock acquisition but excluding COMMIT.
    pub statements: u64,
}

#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "postgres")]
pub use postgres::{PostgresConfig, PostgresOptions, PostgresStore};

impl Store {
    /// Opens a current durable store or initializes an empty one using WAL, FULL
    /// synchronization and foreign keys. Incompatible state is never migrated,
    /// reinterpreted or deleted; disposable development stores need explicit reset.
    ///
    /// # Errors
    /// Returns invalid configuration, database identity/version or SQLite failures.
    pub async fn open(path: impl AsRef<Path>, config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_with_options(path, config, StoreOptions::default()).await
    }

    /// Opens the store with explicit queue and resource budgets.
    ///
    /// # Errors
    /// Returns invalid configuration or database errors.
    pub async fn open_with_options(
        path: impl AsRef<Path>,
        config: StoreConfig,
        options: StoreOptions,
    ) -> Result<Self, StoreError> {
        Self::open_with_sqlite_options(path, config, options.into()).await
    }

    /// Opens a combined file with explicit SQLite cache and store budgets.
    ///
    /// # Errors
    /// Returns invalid configuration, schema or database errors.
    pub async fn open_with_sqlite_options(
        path: impl AsRef<Path>,
        config: StoreConfig,
        options: SqliteOptions,
    ) -> Result<Self, StoreError> {
        validate_config(&config, &options.store)?;
        let connection = Connection::open(path, options.store.queue_capacity).await?;
        Self::initialize(connection, config, options, false).await
    }

    /// Opens an isolated ephemeral store with the same transactional semantics.
    /// Its contents disappear when all handles close; it is not durable recovery.
    ///
    /// # Errors
    /// Returns invalid configuration or SQLite failures.
    pub async fn in_memory(config: StoreConfig) -> Result<Self, StoreError> {
        Self::in_memory_with_options(config, StoreOptions::default()).await
    }

    /// Opens the store with explicit queue and resource budgets.
    ///
    /// # Errors
    /// Returns invalid configuration or database errors.
    pub async fn in_memory_with_options(
        config: StoreConfig,
        options: StoreOptions,
    ) -> Result<Self, StoreError> {
        Self::in_memory_with_sqlite_options(config, options.into()).await
    }

    /// Opens an ephemeral combined store with explicit SQLite cache and store budgets.
    ///
    /// # Errors
    /// Returns invalid configuration or database errors.
    pub async fn in_memory_with_sqlite_options(
        config: StoreConfig,
        options: SqliteOptions,
    ) -> Result<Self, StoreError> {
        validate_config(&config, &options.store)?;
        Self::initialize(
            Connection::open_in_memory(options.store.queue_capacity).await?,
            config,
            options,
            true,
        )
        .await
    }

    pub(crate) fn from_connection(
        connection: Connection,
        config: StoreConfig,
        options: StoreOptions,
    ) -> Self {
        Self {
            binding: None,
            connection,
            config,
            options,
            run_ids: Default::default(),
            documents: Default::default(),
        }
    }

    /// Returns the host-selected bounded database settings.
    pub fn config(&self) -> &StoreConfig {
        &self.config
    }

    /// Returns the deployment budgets selected when opening this store.
    pub fn options(&self) -> &StoreOptions {
        &self.options
    }

    /// Samples connection-local, cumulative write counters. Clones share the
    /// counters; independently opened connections report separately. Sample at
    /// quiescence for a consistent operation/row pair.
    pub fn write_metrics(&self) -> StoreWriteMetrics {
        self.connection.write_metrics()
    }

    /// Returns advisory cumulative publication counters for this shared worker.
    /// SQLite returns zeroes. Sample after quiescing for a consistent snapshot.
    pub fn publication_metrics(&self) -> StorePublicationMetrics {
        self.connection.publication_metrics()
    }

    /// Closes this connection and its clones after queued operations finish.
    /// Separately opened database connections remain usable.
    ///
    /// # Errors
    /// Returns an underlying connection close failure.
    pub async fn close(self) -> Result<(), StoreError> {
        self.connection
            .close()
            .await
            .map_err(|_| StoreError::Closed)
    }

    /// Creates the unfenced run authority row and initial journal/outbox atomically.
    /// The calling service must already validate graph, inputs, principal and host
    /// idempotency. Run IDs are unique; this low-level operation does not infer a
    /// principal-scoped host receipt from equal arguments.
    ///
    /// # Errors
    /// Returns duplicate run, invalid time, codec or database failures.
    /// Split owners reject this low-level path: use [`crate::Runtime::start_run`]
    /// to establish the assignment, executable pin and receipt.
    pub async fn create_run(&self, seed: RunSeed) -> Result<(), StoreError> {
        self.validate_seed(&seed)?;
        let limits = self.config.limits.clone();
        let payload = cbor::encode(
            &Value::Array(vec![
                Value::Text(seed.fingerprint.to_string()),
                Value::Text(seed.root_scope.to_string()),
            ]),
            &self.config.limits,
        )?;
        self.connection.call(move |db| -> Result<(), StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let inserted = tx.execute("INSERT OR IGNORE INTO runs(run_id,fingerprint,root_scope,status,sequence,fence,last_time_ms) VALUES(?1,?2,?3,'running',1,0,?4)", params![seed.run_id.as_str(), seed.fingerprint.to_string(), seed.root_scope.to_string(), seed.timestamp_ms])?;
            if inserted != 1 { return Err(StoreError::Conflict); }
            append_event(&tx, seed.run_id.as_str(), 1, EventMeta { kind: "run_created", actor: &seed.actor, timestamp: seed.timestamp_ms, causation: &seed.causation, command: None }, &payload, &limits)?;
            tx.commit()?;
            Ok(())
        }).await.map_err(StoreError::from_worker)
    }

    fn validate_seed(&self, seed: &RunSeed) -> Result<(), StoreError> {
        if self.binding.is_some() {
            return Err(StoreError::Invalid);
        }
        timestamp(seed.timestamp_ms)?;
        self.check_text(seed.run_id.as_str())?;
        self.check_text(&seed.actor)?;
        self.check_text(&seed.causation)?;
        Ok(())
    }

    /// Reads the authoritative run authority header.
    ///
    /// # Errors
    /// Returns unknown run, corrupt record or database failure.
    pub async fn run_header(&self, run: &RunId) -> Result<RunHeader, StoreError> {
        let run = run.clone();
        self.connection
            .point_read(move |db| load_header(db, &run))
            .await
            .map_err(StoreError::from_worker)
    }

    fn check_text(&self, text: &str) -> Result<(), StoreError> {
        htlk_executable::record_accounting::RecordAccounting::new(&self.config.limits)?
            .text(text, 0)
            .map_err(StoreError::invalid)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Acquisition {
    Authority,
    Due,
    Parked,
}

enum Renewal {
    Expiry(i64),
    Duration(i64),
}

/// Validated run identity and graph selected by the calling runtime service.
#[derive(Clone, Debug)]
pub struct RunSeed {
    /// Unique host-generated run ID.
    pub run_id: RunId,
    /// Registered initial executable fingerprint.
    pub fingerprint: Digest,
    /// Deterministic initial root identity.
    pub root_scope: ScopeInstanceId,
    /// Authenticated or trusted actor attribution.
    pub actor: String,
    /// Host request/command causation identity.
    pub causation: String,
    /// Authoritative nonnegative coordinator timestamp.
    pub timestamp_ms: i64,
}

/// Fenced authority returned by a successful ownership acquisition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunLease {
    run_id: RunId,
    owner: String,
    fence: i64,
}

impl RunLease {
    /// Owned run.
    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    /// Exact coordinator instance name.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Monotonically increasing authority generation.
    pub const fn fence(&self) -> i64 {
        self.fence
    }
}

/// Authoritative run header; no derived scheduler state is stored here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunHeader {
    /// Unique run identity.
    pub run_id: RunId,
    /// Active registered executable.
    pub fingerprint: Digest,
    /// Current root scope instance.
    pub root_scope: ScopeInstanceId,
    /// Immutable if terminal.
    pub status: RunStatus,
    /// Last committed journal sequence.
    pub sequence: i64,
    /// Current coordinator instance, if acquired.
    pub owner: Option<String>,
    /// Current fencing generation.
    pub fence: i64,
    /// Persisted coordinator lease expiry.
    pub expires_at_ms: Option<i64>,
    /// Nondecreasing authoritative timestamp.
    pub last_time_ms: i64,
}

fn stored_status(status: &str) -> Result<RunStatus, StoreError> {
    match status {
        "running" => Ok(RunStatus::Running),
        "succeeded" => Ok(RunStatus::Succeeded),
        "failed" => Ok(RunStatus::Failed),
        "cancelled" => Ok(RunStatus::Cancelled),
        _ => Err(StoreError::Corrupt),
    }
}

fn load_header(db: &rusqlite::Connection, run: &RunId) -> Result<RunHeader, StoreError> {
    let HeaderColumns(fingerprint,root_scope,status,sequence,owner,fence,expires_at_ms,last_time_ms) =
        db.query_row(
            "SELECT fingerprint,root_scope,status,sequence,owner,fence,lease_expires_ms,last_time_ms FROM runs WHERE run_id=?1",
            [run.as_str()], header_columns
        ).optional()?.ok_or(StoreError::Missing)?;
    let status = stored_status(&status)?;
    Ok(RunHeader {
        run_id: run.clone(),
        fingerprint: fingerprint.parse().map_err(StoreError::corrupt)?,
        root_scope: root_scope.parse().map_err(StoreError::corrupt)?,
        status,
        sequence,
        owner,
        fence,
        expires_at_ms,
        last_time_ms,
    })
}

struct HeaderColumns(
    String,
    String,
    String,
    i64,
    Option<String>,
    i64,
    Option<i64>,
    i64,
);

fn header_columns(r: &rusqlite::Row<'_>) -> rusqlite::Result<HeaderColumns> {
    Ok(HeaderColumns(
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
    ))
}

fn check_authority(header: &RunHeader, lease: &RunLease, now: i64) -> Result<(), StoreError> {
    if header.fence != lease.fence
        || header.owner.as_deref() != Some(&lease.owner)
        || header.expires_at_ms.is_none_or(|expiry| now >= expiry)
    {
        return Err(StoreError::Fenced);
    }
    Ok(())
}

fn timestamp(time: i64) -> Result<(), StoreError> {
    if time < 0 {
        Err(StoreError::Invalid)
    } else {
        Ok(())
    }
}

fn check_lease_times(now: i64, expiry: i64) -> Result<(), StoreError> {
    timestamp(now)?;
    if expiry <= now {
        return Err(StoreError::Invalid);
    }
    Ok(())
}

impl StoreOptions {
    fn valid(&self) -> bool {
        (1..=isize::MAX as usize).contains(&self.task_row_bytes)
            && self.remote_task_ceiling > 0
            && self.received_task_ceiling > 0
            && (1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&self.queue_capacity)
            && self.inspection_page_size > 0
            && (1..=32765).contains(&self.checkpoint_group_size)
    }
}

pub(crate) fn validate_config(
    config: &StoreConfig,
    options: &StoreOptions,
) -> Result<(), StoreError> {
    config.limits.validate()?;
    if !options.valid()
        || !(1..=options.page_ceiling.min(u16::MAX as usize)).contains(&config.max_page_size)
        || config.busy_timeout > options.max_busy_timeout
        || config.busy_timeout.as_millis() > i32::MAX as u128
    {
        return Err(StoreError::Invalid);
    }
    Ok(())
}

fn lease_payload(
    owner: &str,
    fence: i64,
    expiry: i64,
    limits: &Limits,
) -> Result<Vec<u8>, StoreError> {
    Ok(cbor::encode(
        &Value::Array(vec![
            Value::Text(owner.into()),
            Value::Integer(fence),
            Value::Integer(expiry),
        ]),
        limits,
    )?)
}

struct EventMeta<'a> {
    kind: &'a str,
    actor: &'a str,
    timestamp: i64,
    causation: &'a str,
    command: Option<&'a str>,
}

fn append_event(
    tx: &rusqlite::Transaction<'_>,
    run: &str,
    sequence: i64,
    event: EventMeta<'_>,
    payload: &[u8],
    limits: &Limits,
) -> Result<(), StoreError> {
    append_journal(tx, (run, sequence), event, payload, limits, false)?;
    tx.execute(
        "INSERT INTO outbox(run_id,sequence) VALUES(?1,?2)",
        params![run, sequence],
    )?;
    Ok(())
}

fn append_journal(
    tx: &rusqlite::Transaction<'_>,
    (run, sequence): (&str, i64),
    event: EventMeta<'_>,
    payload: &[u8],
    limits: &Limits,
    pure_receipt: bool,
) -> Result<(), StoreError> {
    check_journal_row(run, sequence, &event, payload, limits)?;
    tx.execute("INSERT INTO journal(run_id,sequence,event_type,record_version,actor,timestamp_ms,causation,command_id,payload,pure_receipt) VALUES(?1,?2,?3,'0.1',?4,?5,?6,?7,?8,?9)", params![run,sequence,event.kind,event.actor,event.timestamp,event.causation,event.command,payload,pure_receipt])?;
    inspection::project(tx, run, event.kind, payload, limits)?;
    Ok(())
}

fn check_journal_row(
    run: &str,
    sequence: i64,
    event: &EventMeta<'_>,
    payload: &[u8],
    limits: &Limits,
) -> Result<(), StoreError> {
    // Bound the complete logical row, including the opaque payload bytes,
    // before either the single-row or ordered bulk insert.
    let representation = event_value(run, sequence, event, payload);
    htlk_executable::record_accounting::RecordAccounting::new(limits)?
        .value(&representation, 0)
        .map_err(StoreError::invalid)?;
    Ok(())
}

fn event_value(run: &str, sequence: i64, event: &EventMeta<'_>, payload: &[u8]) -> Value {
    Value::Array(vec![
        Value::Text(run.into()),
        Value::Integer(sequence),
        Value::Text(event.kind.into()),
        Value::Text("0.1".into()),
        Value::Text(event.actor.into()),
        Value::Integer(event.timestamp),
        Value::Text(event.causation.into()),
        event.command.map_or(Value::Null, |s| Value::Text(s.into())),
        Value::Bytes(payload.to_vec()),
    ])
}

/// Storage failure categories. Display/Debug omit database paths, record contents
/// and backend diagnostic text; the trusted host chooses diagnostic logging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoreError {
    /// Trusted external-work call or concurrency allowance is exhausted.
    Budget,
    /// An acceptance predicate expired at the authoritative commit timestamp.
    Deadline(FailureCode),
    /// An authoritative retention tombstone records deliberate expiry.
    Expired,
    /// Backend database operation failed.
    Database,
    /// Commit acknowledgment or synchronous replication confirmation is uncertain.
    /// The connection is unusable; reopen and reconcile the original identity.
    /// A recovered local receipt alone does not prove replicated durability.
    CommitUnknown,
    /// Connection worker is unavailable.
    Closed,
    /// Database identity/version is incompatible.
    Schema,
    /// Requested record does not exist.
    Missing,
    /// Duplicate identity or stale expected revision.
    Conflict,
    /// Internal command identity was reused for different semantic arguments.
    IdempotencyConflict,
    /// Coordinator authority expired or was superseded.
    Fenced,
    /// Run or record already committed its terminal state.
    Terminal,
    /// Invalid configuration, timestamp or bounded metadata.
    Invalid,
    /// Stored representation violates an integrity invariant.
    Corrupt,
}

impl StoreError {
    // Conversion failures in a proposed command are distinct from failures
    // reading an authoritative record, even when both use the same codec.
    pub(crate) fn invalid<E>(_: E) -> Self {
        Self::Invalid
    }

    pub(crate) fn corrupt<E>(_: E) -> Self {
        Self::Corrupt
    }

    /// Runtime classification for operational handling; missing/conflict detail
    /// remains a host API concern rather than being guessed from backend text.
    pub const fn code(self) -> FailureCode {
        match self {
            Self::Budget => FailureCode::Budget,
            Self::Deadline(code) => code,
            Self::Expired => FailureCode::RetentionExpired,
            Self::Fenced => FailureCode::Fenced,
            Self::Corrupt => FailureCode::Digest,
            Self::Invalid => FailureCode::Input,
            Self::IdempotencyConflict => FailureCode::IdempotencyConflict,
            _ => FailureCode::Invariant,
        }
    }

    fn from_worker(error: WorkerError<Self>) -> Self {
        match error {
            WorkerError::Error(error) => error,
            WorkerError::Database(error) => error.into(),
            _ => Self::Closed,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Budget => "runtime external-work budget is exhausted",
            Self::Deadline(_) => "runtime acceptance deadline elapsed",
            Self::Expired => "runtime artifact retention expired",
            Self::Conflict => "runtime record conflicts with committed state",
            Self::IdempotencyConflict => "runtime command identifies different semantic arguments",
            Self::Fenced => "runtime coordinator authority is stale",
            Self::Terminal => "runtime state is already terminal",
            other => other.storage_message(),
        })
    }
}

impl StoreError {
    fn storage_message(&self) -> &'static str {
        match self {
            Self::Database => "runtime database operation failed",
            Self::CommitUnknown => "runtime database commit outcome is uncertain",
            Self::Closed => "runtime database connection is closed",
            Self::Schema => {
                "runtime database schema is incompatible; explicitly rebuild disposable development state"
            },
            Self::Missing => "runtime record was not found",
            Self::Invalid => "invalid runtime storage request",
            _ => "runtime stored data failed integrity checks",
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        match error {
            rusqlite::Error::Missing => Self::Missing,
            rusqlite::Error::Invalid => Self::Invalid,
            #[cfg(feature = "postgres")]
            rusqlite::Error::CommitUnknown => Self::CommitUnknown,
            #[cfg(feature = "postgres")]
            rusqlite::Error::Schema => Self::Schema,
            #[cfg(feature = "postgres")]
            rusqlite::Error::Corrupt => Self::Corrupt,
            _ => Self::Database,
        }
    }
}

impl From<WorkerError<rusqlite::Error>> for StoreError {
    fn from(error: WorkerError<rusqlite::Error>) -> Self {
        match error {
            WorkerError::Error(error) | WorkerError::Database(error) => error.into(),
            WorkerError::Closed => Self::Closed,
        }
    }
}

#[cfg(feature = "sqlite")]
impl From<::rusqlite::Error> for StoreError {
    fn from(_: ::rusqlite::Error) -> Self {
        Self::Database
    }
}

impl From<cbor::Error> for StoreError {
    fn from(_: cbor::Error) -> Self {
        Self::Invalid
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
