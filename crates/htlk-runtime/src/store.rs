//! Trusted transactional coordination infrastructure. This is a storage boundary for
//! coordinators, not an authenticated host API. It exposes no raw SQL connection.
//! Database transactions, not actor mailboxes, establish fenced run authority.

use crate::store_db as rusqlite;
use crate::store_db::{OptionalExtension, TransactionBehavior, params};
use crate::{
    failure::FailureCode,
    identity::{RunId, ScopeInstanceId},
    records::RunStatus,
    sqlite_worker::{Connection, Error as WorkerError},
};
use htlk_executable::{
    cbor::{self, Limits, Value},
    digest::Digest,
};
use std::{fmt, path::Path, time::Duration};

const SCHEMA_VERSION: i64 = 20;
const APPLICATION_ID: i64 = 0x48544c4b;
const SCHEMA: &str = include_str!("store.sql");
const REGISTRATION_SCHEMA: &str = include_str!("store_registration.sql");
const ARTIFACT_SCHEMA: &str = include_str!("store_artifacts.sql");
const RUN_SCHEMA: &str = include_str!("store_runs.sql");
const LATE_SCHEMA: &str = include_str!("store_late.sql");
const MCP_SCHEMA: &str = include_str!("store_mcp.sql");
const MCP_URL_SCHEMA: &str = include_str!("store_mcp_url.sql");
const MCP_SUBSCRIPTIONS_SCHEMA: &str = include_str!("store_mcp_subscriptions.sql");
const MCP_TASKS_SCHEMA: &str = include_str!("store_mcp_tasks.sql");
const MCP_REMOTE_TASKS_SCHEMA: &str = include_str!("store_mcp_remote_tasks.sql");
const INSPECTION_SCHEMA: &str = include_str!("store_inspection.sql");
#[path = "store_inspection.rs"]
mod inspection;
pub(crate) use inspection::ProjectionBatch;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub(crate) use inspection::flush_projection;
pub use inspection::{
    HistoricalRecord, InspectionArtifactState, InspectionChange, InspectionRunFilter,
    InspectionRunPage, InspectionSnapshot, StorePosition,
};
#[path = "store_mcp.rs"]
mod mcp;
pub use mcp::{
    McpJournalFact, McpLateReply, McpOwnerUsage, McpReceivedTask, McpReceivedTaskLimits,
    McpReceivedTaskPage, McpReceivedTaskResult, McpReceivedTaskStatus, McpRemoteTaskRecord,
    McpStoredInteraction, McpStoredSession, McpStoredSubscription, McpSubscriptionAction,
    McpSubscriptionClaim, McpSubscriptionIntent, McpSubscriptionLimits, McpSubscriptionOperation,
    McpSubscriptionOutcome, McpSubscriptionState, McpWorkClaim, McpWorkState,
};
#[path = "store_partitions.rs"]
mod partitions;
#[path = "store_retention.rs"]
mod retention;
pub use partitions::{PartitionPositions, StorePartitions};

#[path = "store_execution.rs"]
mod execution;
pub(crate) use execution::{DeadlineObservation, DeadlineTarget};

#[path = "store_runs.rs"]
pub(crate) mod runs;

#[path = "store/artifacts/mod.rs"]
mod artifacts;

#[path = "store/registration.rs"]
mod registration;

#[path = "store_replay.rs"]
mod replay;
#[path = "store_transitions.rs"]
mod transitions;
pub use replay::{ReplayState, ReplayedStartReceipt};
pub(crate) use transitions::GraphResponseCommit;
pub use transitions::{
    CommitReceipt, JournalEntry, JournalEvent, OutboxNotice, RecordFamily, RecordKey, RecordWrite,
    RootReplacement, StoredRecord, Transition, TransitionContext,
};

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
impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            busy_timeout: Duration::from_secs(5),
            max_page_size: 256,
        }
    }
}

/// Cloneable asynchronous storage handle. Clones share a connection worker;
/// independently opened handles arbitrate authority through database transactions.
#[derive(Clone)]
pub struct Store {
    pub(crate) connection: Connection,
    pub(crate) config: StoreConfig,
    pub(crate) run_ids: std::sync::Arc<tokio::sync::Mutex<Option<runs::RunIdBlock>>>,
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
pub use crate::store_postgres::{PostgresConfig, PostgresStore};

impl Store {
    /// Opens a current durable store or initializes an empty one using WAL, FULL
    /// synchronization and foreign keys. Incompatible state is never migrated,
    /// reinterpreted or deleted; disposable development stores need explicit reset.
    ///
    /// # Errors
    /// Returns invalid configuration, database identity/version or SQLite failures.
    pub async fn open(path: impl AsRef<Path>, config: StoreConfig) -> Result<Self, StoreError> {
        validate_config(&config)?;
        let connection = Connection::open(path).await?;
        Self::initialize(connection, config, false).await
    }
    /// Opens an isolated ephemeral store with the same transactional semantics.
    /// Its contents disappear when all handles close; it is not durable recovery.
    ///
    /// # Errors
    /// Returns invalid configuration or SQLite failures.
    pub async fn in_memory(config: StoreConfig) -> Result<Self, StoreError> {
        validate_config(&config)?;
        Self::initialize(Connection::open_in_memory().await?, config, true).await
    }
    async fn initialize(
        connection: Connection,
        config: StoreConfig,
        memory: bool,
    ) -> Result<Self, StoreError> {
        let busy = config.busy_timeout;
        let maximum = config.limits.max_document_bytes;
        connection
            .call(move |db| -> Result<(), StoreError> {
                db.set_max_field_bytes(maximum);
                db.busy_timeout(busy)?;
                db.pragma_update(None, "foreign_keys", true)?;
                db.pragma_update(None, "synchronous", "FULL")?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let application: i64 =
                    tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
                let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
                if version == 0 && application == 0 {
                    let tables: i64 = tx.query_row(
                        "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                        [],
                        |r| r.get(0),
                    )?;
                    if tables != 0 {
                        return Err(StoreError::Schema);
                    }
                    tx.execute_batch(SCHEMA)?;
                    tx.execute_batch(REGISTRATION_SCHEMA)?;
                    tx.execute_batch(ARTIFACT_SCHEMA)?;
                    tx.execute_batch(RUN_SCHEMA)?;
                    tx.execute_batch(LATE_SCHEMA)?;
                    tx.execute_batch(MCP_SCHEMA)?;
                    tx.execute_batch(MCP_URL_SCHEMA)?;
                    tx.execute_batch(MCP_SUBSCRIPTIONS_SCHEMA)?;
                    tx.execute_batch(MCP_TASKS_SCHEMA)?;
                    tx.execute_batch(MCP_REMOTE_TASKS_SCHEMA)?;
                    tx.execute_batch(INSPECTION_SCHEMA)?;
                    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
                } else if application != APPLICATION_ID || version != SCHEMA_VERSION {
                    return Err(StoreError::Schema);
                }
                tx.commit()?;
                if !memory {
                    db.pragma_update(None, "journal_mode", "WAL")?;
                    let mode: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
                    if mode != "wal" {
                        return Err(StoreError::Schema);
                    }
                }
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)?;
        Ok(Self::from_connection(connection, config))
    }
    pub(crate) fn from_connection(connection: Connection, config: StoreConfig) -> Self {
        Self {
            connection,
            config,
            run_ids: Default::default(),
        }
    }
    /// Returns the host-selected bounded database settings.
    pub fn config(&self) -> &StoreConfig {
        &self.config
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
    pub async fn create_run(&self, seed: RunSeed) -> Result<(), StoreError> {
        timestamp(seed.timestamp_ms)?;
        self.check_text(seed.run_id.as_str())?;
        self.check_text(&seed.actor)?;
        self.check_text(&seed.causation)?;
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

    /// Acquires an unowned or expired run with a strictly higher fence. Owner names
    /// must identify coordinator instances, not reusable user/session identities.
    /// Time is clamped to the last committed coordinator timestamp.
    ///
    /// # Errors
    /// Returns active ownership, terminal run, invalid time or database failures.
    pub async fn acquire(
        &self,
        run: &RunId,
        owner: String,
        now_ms: i64,
        expires_at_ms: i64,
    ) -> Result<RunLease, StoreError> {
        self.acquire_inner(run, owner, now_ms, expires_at_ms, Acquisition::Authority)
            .await
    }

    pub(crate) async fn acquire_inner(
        &self,
        run: &RunId,
        owner: String,
        now_ms: i64,
        expires_at_ms: i64,
        acquisition: Acquisition,
    ) -> Result<RunLease, StoreError> {
        check_lease_times(now_ms, expires_at_ms)?;
        self.check_text(&owner)?;
        let limits = self.config.limits.clone();
        let run = run.clone();
        self.connection.write_run(run.to_string(), move |db| -> Result<RunLease, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let header = load_header(&tx, &run)?;
            if header.status.is_terminal() { return Err(StoreError::Terminal); }
            if acquisition == Acquisition::Parked {
                let parked: bool = tx.query_row("SELECT owner IS NULL AND eligible_at_ms>0 FROM runs WHERE run_id=?1", [run.as_str()], |row| row.get(0))?;
                if !parked { return Err(StoreError::Fenced); }
            }
            let now = now_ms.max(header.last_time_ms);
            if expires_at_ms <= now { return Err(StoreError::Invalid); }
            if header.owner.is_some() && header.expires_at_ms.is_some_and(|expiry| expiry > now) { return Err(StoreError::Fenced); }
            let fence = header.fence.checked_add(1).ok_or(StoreError::Invalid)?;
            let sequence = header.sequence.checked_add(1).ok_or(StoreError::Invalid)?;
            let updated = if acquisition == Acquisition::Due {
                tx.execute("UPDATE runs SET owner=?2,fence=?3,lease_expires_ms=?4,eligible_at_ms=?4,sequence=?5,last_time_ms=?6 WHERE run_id=?1 AND eligible_at_ms<=?6", params![run.as_str(), owner, fence, expires_at_ms, sequence, now])?
            } else {
                tx.execute("UPDATE runs SET owner=?2,fence=?3,lease_expires_ms=?4,eligible_at_ms=?4,sequence=?5,last_time_ms=?6 WHERE run_id=?1", params![run.as_str(), owner, fence, expires_at_ms, sequence, now])?
            };
            if updated != 1 { return Err(StoreError::Fenced); }
            let payload = lease_payload(&owner, fence, expires_at_ms, &limits)?;
            append_event(&tx, run.as_str(), sequence, EventMeta { kind: "ownership_acquired", actor: &owner, timestamp: now, causation: "ownership", command: None }, &payload, &limits)?;
            tx.commit()?;
            Ok(RunLease { run_id: run, owner, fence })
        }).await.map_err(StoreError::from_worker)
    }

    /// Extends current ownership without changing its fence. Expired or superseded
    /// owners cannot renew; reacquisition requires a new fence.
    ///
    /// # Errors
    /// Returns stale authority, terminal run, invalid time or database failures.
    pub async fn renew(
        &self,
        lease: &RunLease,
        now_ms: i64,
        expires_at_ms: i64,
    ) -> Result<(), StoreError> {
        check_lease_times(now_ms, expires_at_ms)?;
        self.renew_inner(lease, now_ms, Renewal::Expiry(expires_at_ms))
            .await
    }

    pub(crate) async fn renew_for(
        &self,
        lease: &RunLease,
        observed: i64,
        duration: i64,
    ) -> Result<(), StoreError> {
        timestamp(observed)?;
        self.renew_inner(lease, observed, Renewal::Duration(duration))
            .await
    }

    async fn renew_inner(
        &self,
        lease: &RunLease,
        now_ms: i64,
        renewal: Renewal,
    ) -> Result<(), StoreError> {
        let limits = self.config.limits.clone();
        let lease = lease.clone();
        self.connection.write_run(lease.run_id().to_string(), move |db| -> Result<(), StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let header = load_header(&tx, &lease.run_id)?;
            let (now, expires_at_ms) = match renewal {
                Renewal::Expiry(expiry) => (now_ms.max(header.last_time_ms), expiry),
                Renewal::Duration(duration) => {
                    let now = runs::observed_time(&tx, now_ms)?.max(header.last_time_ms);
                    (now, now.saturating_add(duration))
                }
            };
            check_authority(&header, &lease, now)?;
            if header.status.is_terminal() { return Err(StoreError::Terminal); }
            if expires_at_ms <= now || header.expires_at_ms.is_some_and(|old| expires_at_ms < old) { return Err(StoreError::Invalid); }
            let sequence = header.sequence.checked_add(1).ok_or(StoreError::Invalid)?;
            tx.execute("UPDATE runs SET lease_expires_ms=?2,eligible_at_ms=?2,sequence=?3,last_time_ms=?4 WHERE run_id=?1", params![lease.run_id.as_str(), expires_at_ms, sequence, now])?;
            let payload = lease_payload(&lease.owner, lease.fence, expires_at_ms, &limits)?;
            append_event(&tx, lease.run_id.as_str(), sequence, EventMeta { kind: "ownership_renewed", actor: &lease.owner, timestamp: now, causation: "ownership", command: None }, &payload, &limits)?;
            tx.commit()?;
            Ok(())
        }).await.map_err(StoreError::from_worker)
    }
    /// Reads the authoritative run authority header.
    ///
    /// # Errors
    /// Returns unknown run, corrupt record or database failure.
    pub async fn run_header(&self, run: &RunId) -> Result<RunHeader, StoreError> {
        let run = run.clone();
        self.connection
            .read(move |db| load_header(db, &run))
            .await
            .map_err(StoreError::from_worker)
    }
    fn check_text(&self, text: &str) -> Result<(), StoreError> {
        htlk_executable::record_accounting::RecordAccounting::new(&self.config.limits)?
            .text(text, 0)
            .map_err(|_| StoreError::Invalid)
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

fn load_header(db: &rusqlite::Connection, run: &RunId) -> Result<RunHeader, StoreError> {
    let row = db.query_row("SELECT fingerprint,root_scope,status,sequence,owner,fence,lease_expires_ms,last_time_ms FROM runs WHERE run_id=?1", [run.as_str()], |r| {
        Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,i64>(5)?,r.get::<_,Option<i64>>(6)?,r.get::<_,i64>(7)?))
    }).optional()?.ok_or(StoreError::Missing)?;
    let status = match row.2.as_str() {
        "running" => RunStatus::Running,
        "succeeded" => RunStatus::Succeeded,
        "failed" => RunStatus::Failed,
        "cancelled" => RunStatus::Cancelled,
        _ => return Err(StoreError::Corrupt),
    };
    Ok(RunHeader {
        run_id: run.clone(),
        fingerprint: row.0.parse().map_err(|_| StoreError::Corrupt)?,
        root_scope: row.1.parse().map_err(|_| StoreError::Corrupt)?,
        status,
        sequence: row.3,
        owner: row.4,
        fence: row.5,
        expires_at_ms: row.6,
        last_time_ms: row.7,
    })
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
pub(crate) fn validate_config(config: &StoreConfig) -> Result<(), StoreError> {
    config.limits.validate()?;
    if config.max_page_size == 0
        || config.max_page_size > 4096
        || config.busy_timeout > Duration::from_secs(60)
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
    append_journal(tx, run, sequence, event, payload, limits, false)?;
    tx.execute(
        "INSERT INTO outbox(run_id,sequence) VALUES(?1,?2)",
        params![run, sequence],
    )?;
    Ok(())
}
fn append_journal(
    tx: &rusqlite::Transaction<'_>,
    run: &str,
    sequence: i64,
    event: EventMeta<'_>,
    payload: &[u8],
    limits: &Limits,
    pure_receipt: bool,
) -> Result<(), StoreError> {
    // Journal rows are private records. Bound the complete logical row before it
    // becomes authoritative, including the opaque already-bounded payload bytes.
    let representation = event_value(run, sequence, &event, payload);
    htlk_executable::record_accounting::RecordAccounting::new(limits)?
        .value(&representation, 0)
        .map_err(|_| StoreError::Invalid)?;
    tx.execute("INSERT INTO journal(run_id,sequence,event_type,record_version,actor,timestamp_ms,causation,command_id,payload,pure_receipt) VALUES(?1,?2,?3,'0.1',?4,?5,?6,?7,?8,?9)", params![run,sequence,event.kind,event.actor,event.timestamp,event.causation,event.command,payload,pure_receipt])?;
    inspection::project(tx, run, event.kind, payload, limits)?;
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
            Self::Database => "runtime database operation failed",
            Self::CommitUnknown => "runtime database commit outcome is uncertain",
            Self::Closed => "runtime database connection is closed",
            Self::Schema => "runtime database schema is incompatible; explicitly rebuild disposable development state",
            Self::Missing => "runtime record was not found",
            Self::Conflict => "runtime record conflicts with committed state",
            Self::IdempotencyConflict => "runtime command identifies different semantic arguments",
            Self::Fenced => "runtime coordinator authority is stale",
            Self::Terminal => "runtime state is already terminal",
            Self::Invalid => "invalid runtime storage request",
            Self::Corrupt => "runtime stored data failed integrity checks",
        })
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
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    struct TempDb(PathBuf);
    impl TempDb {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let directory = std::env::temp_dir().join(format!(
                "htlk-store-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&directory).unwrap();
            Self(directory)
        }
        fn path(&self) -> PathBuf {
            self.0.join("runtime.sqlite")
        }
    }
    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn seed(name: &str) -> RunSeed {
        let run_id = RunId::new(name.into(), &Limits::default()).unwrap();
        RunSeed {
            root_scope: ScopeInstanceId::root(&run_id, &Limits::default()).unwrap(),
            run_id,
            fingerprint: Digest::from_bytes([1; 32]),
            actor: "principal".into(),
            causation: "start-request".into(),
            timestamp_ms: 0,
        }
    }
    async fn counts(store: &SqliteStore) -> (i64, i64, i64) {
        store
            .connection
            .call(|db| -> Result<_, StoreError> {
                Ok((
                    db.query_row("SELECT count(*) FROM runs", [], |r| r.get(0))?,
                    db.query_row("SELECT count(*) FROM journal", [], |r| r.get(0))?,
                    db.query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))?,
                ))
            })
            .await
            .unwrap()
    }

    fn write(id: &str, revision: Option<i64>, final_record: bool, value: i64) -> RecordWrite {
        RecordWrite {
            key: RecordKey {
                family: RecordFamily::Observation,
                id: id.into(),
            },
            expected_revision: revision,
            final_record,
            payload: Value::Integer(value),
        }
    }
    fn transition(command: &str, writes: Vec<RecordWrite>, time: i64) -> Transition {
        Transition {
            context: TransitionContext {
                command_id: command.into(),
                actor: "principal".into(),
                causation: "request".into(),
                timestamp_ms: time,
            },
            writes,
            next_status: None,
            root: None,
            expected_fingerprint: None,
        }
    }

    #[test]
    fn atomic_records_terminal_outcome_and_duplicate_receipts_share_one_commit() {
        actix::System::new().block_on(async {
            let store = SqliteStore::in_memory(StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease = store
                .acquire(&run.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            let mut proposed = transition(
                "accept",
                vec![
                    write("node", None, true, 42),
                    write("output", None, true, 7),
                ],
                1,
            );
            proposed.next_status = Some(RunStatus::Succeeded);
            let receipt = store.commit(&lease, proposed.clone()).await.unwrap();
            assert_eq!(receipt.sequence, 3);
            let mut duplicate = proposed.clone();
            duplicate.context.timestamp_ms = 2;
            assert_eq!(store.commit(&lease, duplicate).await.unwrap(), receipt);
            assert_eq!(counts(&store).await, (1, 3, 3));
            assert_eq!(
                store.run_header(&run.run_id).await.unwrap().status,
                RunStatus::Succeeded
            );
            assert_eq!(
                store
                    .record(&run.run_id, &proposed.writes[0].key)
                    .await
                    .unwrap()
                    .payload,
                Value::Integer(42)
            );
            proposed.writes[0].payload = Value::Integer(99);
            assert_eq!(
                store.commit(&lease, proposed).await,
                Err(StoreError::IdempotencyConflict)
            );
            assert_eq!(
                store.commit(&lease, transition("late", vec![], 3)).await,
                Err(StoreError::Terminal)
            );
        });
    }

    #[test]
    fn committing_timestamp_rejects_success_after_a_worker_deadline_check() {
        actix::System::new().block_on(async {
            let store = SqliteStore::in_memory(StoreConfig::default())
                .await
                .unwrap();
            let seed = seed("deadline");
            store.create_run(seed.clone()).await.unwrap();
            let lease = store
                .acquire(&seed.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            let mut write = write("scope", None, true, 0);
            write.key.family = RecordFamily::Scope;
            write.payload = Value::Map(
                cbor::Map::try_from_entries([
                    ("status".into(), Value::Text("succeeded".into())),
                    ("deadline_ms".into(), Value::Integer(2)),
                ])
                .unwrap(),
            );
            assert_eq!(
                store
                    .commit(&lease, transition("late", vec![write.clone()], 2))
                    .await,
                Err(StoreError::Deadline(FailureCode::Timeout))
            );
            assert_eq!(
                store.record(&seed.run_id, &write.key).await,
                Err(StoreError::Missing)
            );
            assert_eq!(store.run_header(&seed.run_id).await.unwrap().sequence, 2);
        });
    }

    #[test]
    fn stale_or_final_record_rolls_back_other_writes_and_creates_no_receipt() {
        actix::System::new().block_on(async {
            let store = SqliteStore::in_memory(StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease = store
                .acquire(&run.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            store
                .commit(
                    &lease,
                    transition("initial", vec![write("z", None, false, 1)], 1),
                )
                .await
                .unwrap();
            let a = write("a", None, false, 2);
            assert_eq!(
                store
                    .commit(
                        &lease,
                        transition("stale", vec![a.clone(), write("z", Some(99), false, 3)], 2)
                    )
                    .await,
                Err(StoreError::Conflict)
            );
            assert_eq!(
                store.record(&run.run_id, &a.key).await,
                Err(StoreError::Missing)
            );
            assert_eq!(counts(&store).await, (1, 3, 3));
            store
                .commit(
                    &lease,
                    transition("finish", vec![write("z", Some(1), true, 4)], 3),
                )
                .await
                .unwrap();
            assert_eq!(
                store
                    .commit(
                        &lease,
                        transition("revive", vec![a.clone(), write("z", Some(2), false, 5)], 4)
                    )
                    .await,
                Err(StoreError::Terminal)
            );
            assert_eq!(
                store.record(&run.run_id, &a.key).await,
                Err(StoreError::Missing)
            );
        });
    }

    #[test]
    fn late_old_owner_is_fenced_but_new_owner_can_retrieve_same_command_receipt() {
        actix::System::new().block_on(async {
            let store = SqliteStore::in_memory(StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            store.create_run(run.clone()).await.unwrap();
            let old = store
                .acquire(&run.run_id, "old".into(), 0, 10)
                .await
                .unwrap();
            let original = transition("decision", vec![write("node", None, false, 1)], 1);
            let receipt = store.commit(&old, original.clone()).await.unwrap();
            let new = store
                .acquire(&run.run_id, "new".into(), 10, 20)
                .await
                .unwrap();
            let mut retry = original;
            retry.context.timestamp_ms = 11;
            assert_eq!(
                store.commit(&old, retry.clone()).await,
                Err(StoreError::Fenced)
            );
            assert_eq!(store.commit(&new, retry).await.unwrap(), receipt);
            assert_eq!(counts(&store).await, (1, 4, 4));
        });
    }

    #[test]
    fn publication_failure_rolls_back_records_root_status_journal_and_receipt() {
        actix::System::new().block_on(async {
            let store=SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            let run=seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease=store.acquire(&run.run_id,"owner".into(),0,100).await.unwrap();
            let original=store.run_header(&run.run_id).await.unwrap();
            store.connection.call(|db|db.execute_batch("CREATE TRIGGER fail_outbox BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT,'injected'); END;")).await.unwrap();
            let record=write("node",None,true,1);
            let mut proposal=transition("accept",vec![record.clone()],1);
            proposal.next_status=Some(RunStatus::Succeeded);
            proposal.root=Some(RootReplacement{fingerprint:Digest::from_bytes([3;32]),root_scope:ScopeInstanceId::extended_root(&run.run_id,1,&Limits::default()).unwrap()});
            assert_eq!(store.commit(&lease,proposal.clone()).await,Err(StoreError::Database));
            assert_eq!(store.run_header(&run.run_id).await.unwrap(),original);
            assert_eq!(store.record(&run.run_id,&record.key).await,Err(StoreError::Missing));
            assert_eq!(counts(&store).await,(1,2,2));
            store.connection.call(|db|db.execute_batch("DROP TRIGGER fail_outbox;")).await.unwrap();
            assert_eq!(store.commit(&lease,proposal).await.unwrap().sequence,3);
        });
    }

    #[test]
    fn bounded_journal_pages_replay_rows_and_receipts_without_storage_or_dispatch() {
        actix::System::new().block_on(async {
            let temporary = TempDb::new();
            let store = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease = store
                .acquire(&run.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            store
                .commit(
                    &lease,
                    transition("admit", vec![write("node", None, false, 1)], 1),
                )
                .await
                .unwrap();
            store.renew(&lease, 2, 200).await.unwrap();
            let mut finish = transition("accept", vec![write("node", Some(1), true, 42)], 3);
            finish.next_status = Some(RunStatus::Succeeded);
            let receipt = store.commit(&lease, finish).await.unwrap();
            let first = store.journal(&run.run_id, 0, 2).await.unwrap();
            let mut replay = ReplayState::begin(&first[0], &Limits::default()).unwrap();
            replay.apply(&first[1], &Limits::default()).unwrap();
            let mut after = 2;
            loop {
                let page = store.journal(&run.run_id, after, 2).await.unwrap();
                if page.is_empty() {
                    break;
                }
                for event in &page {
                    replay.apply(event, &Limits::default()).unwrap();
                    after = event.sequence;
                }
            }
            assert_eq!(
                replay.header(),
                &store.run_header(&run.run_id).await.unwrap()
            );
            let key = write("node", None, false, 0).key;
            assert_eq!(
                replay.record(&key).unwrap(),
                &store.record(&run.run_id, &key).await.unwrap()
            );
            assert_eq!(replay.command("accept").unwrap().1, receipt);
            let recorded = store
                .connection
                .call(|db| {
                    db.query_row(
                        "SELECT request_digest FROM commands WHERE command_id='accept'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                })
                .await
                .unwrap();
            assert_eq!(replay.command("accept").unwrap().0.to_string(), recorded);
            let notices = store.pending_outbox(100).await.unwrap();
            assert_eq!(notices.len(), 5);
            assert_eq!(store.pending_outbox(100).await.unwrap(), notices);
            for notice in &notices {
                store.acknowledge(notice).await.unwrap();
                store.acknowledge(notice).await.unwrap();
            }
            assert!(store.pending_outbox(100).await.unwrap().is_empty());
            store.close().await.unwrap();
            let reopened = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            assert_eq!(
                reopened.run_header(&run.run_id).await.unwrap(),
                *replay.header()
            );
            assert!(reopened.pending_outbox(100).await.unwrap().is_empty());
            reopened.close().await.unwrap();
        });
    }

    #[test]
    fn replay_rejects_sequence_gaps_changed_fences_and_final_record_rewrites() {
        actix::System::new().block_on(async {
            let store = SqliteStore::in_memory(StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease = store
                .acquire(&run.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            store
                .commit(
                    &lease,
                    transition("accept", vec![write("node", None, true, 42)], 1),
                )
                .await
                .unwrap();
            let events = store.journal(&run.run_id, 0, 10).await.unwrap();
            let mut replay = ReplayState::begin(&events[0], &Limits::default()).unwrap();
            assert_eq!(
                replay.apply(&events[2], &Limits::default()),
                Err(StoreError::Corrupt)
            );
            let mut changed = events[1].clone();
            let Value::Array(ref mut values) = changed.payload else {
                panic!()
            };
            values[1] = Value::Integer(99);
            assert_eq!(
                replay.apply(&changed, &Limits::default()),
                Err(StoreError::Corrupt)
            );
            replay.apply(&events[1], &Limits::default()).unwrap();
            replay.apply(&events[2], &Limits::default()).unwrap();
            let mut rewrite = events[2].clone();
            rewrite.sequence = 4;
            rewrite.command_id = Some("rewrite".into());
            let Value::Array(ref mut wrapper) = rewrite.payload else {
                panic!()
            };
            let Value::Array(ref mut body) = wrapper[2] else {
                panic!()
            };
            let Value::Array(ref mut writes) = body[0] else {
                panic!()
            };
            let Value::Array(ref mut record) = writes[0] else {
                panic!()
            };
            record[2] = Value::Integer(1);
            assert_eq!(
                replay.apply(&rewrite, &Limits::default()),
                Err(StoreError::Corrupt)
            );
        });
    }

    #[test]
    fn concurrent_expected_revision_acceptance_has_exactly_one_commit() {
        actix::System::new().block_on(async {
            let temporary = TempDb::new();
            let first = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            let second = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            first.create_run(run.clone()).await.unwrap();
            let lease = first
                .acquire(&run.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            first
                .commit(
                    &lease,
                    transition("initial", vec![write("node", None, false, 0)], 1),
                )
                .await
                .unwrap();
            let lease_a = lease.clone();
            let lease_b = lease.clone();
            let a = first.clone();
            let b = second.clone();
            let a = actix::spawn(async move {
                a.commit(
                    &lease_a,
                    transition("worker-a", vec![write("node", Some(1), false, 1)], 2),
                )
                .await
            });
            let b = actix::spawn(async move {
                b.commit(
                    &lease_b,
                    transition("worker-b", vec![write("node", Some(1), false, 2)], 2),
                )
                .await
            });
            let (a, b) = (a.await.unwrap(), b.await.unwrap());
            assert_ne!(a.is_ok(), b.is_ok());
            assert_eq!(a.err().or(b.err()), Some(StoreError::Conflict));
            let record = first
                .record(&run.run_id, &write("node", None, false, 0).key)
                .await
                .unwrap();
            assert_eq!(record.revision, 2);
            assert_eq!(counts(&first).await, (1, 4, 4));
            first.close().await.unwrap();
            second.close().await.unwrap();
        });
    }

    #[test]
    fn aggregate_pages_limits_and_corrupt_record_reads_are_enforced() {
        actix::System::new().block_on(async {
            let mut config = StoreConfig::default();
            config.limits.max_document_bytes = 512;
            let store = SqliteStore::in_memory(config).await.unwrap();
            let run = seed("run");
            store.create_run(run.clone()).await.unwrap();
            let lease = store
                .acquire(&run.run_id, "owner".into(), 0, 100)
                .await
                .unwrap();
            for index in 0..10 {
                store
                    .commit(
                        &lease,
                        transition(
                            &format!("decision-{index}"),
                            vec![write(
                                "node",
                                if index == 0 { None } else { Some(index) },
                                false,
                                index,
                            )],
                            index + 1,
                        ),
                    )
                    .await
                    .unwrap();
            }
            assert_eq!(
                store.journal(&run.run_id, 0, 0).await,
                Err(StoreError::Invalid)
            );
            assert_eq!(
                store.journal(&run.run_id, -1, 1).await,
                Err(StoreError::Invalid)
            );
            assert_eq!(store.pending_outbox(4097).await, Err(StoreError::Invalid));
            let mut total = 0;
            let mut after = 0;
            loop {
                let page = store.journal(&run.run_id, after, 256).await.unwrap();
                if page.is_empty() {
                    break;
                }
                assert!(page.len() < 12);
                total += page.len();
                after = page.last().unwrap().sequence;
            }
            assert_eq!(total, 12);
            let prior = store.run_header(&run.run_id).await.unwrap();
            let mut oversized = transition("too-large", vec![write("large", None, false, 0)], 20);
            oversized.writes[0].payload = Value::Bytes(vec![0; 512]);
            assert_eq!(
                store.commit(&lease, oversized).await,
                Err(StoreError::Invalid)
            );
            assert_eq!(store.run_header(&run.run_id).await.unwrap(), prior);
            store
                .connection
                .call(|db| {
                    db.execute(
                        "UPDATE checkpoint_payloads SET payload=x'ff' WHERE payload_digest IN (SELECT payload_digest FROM record_heads WHERE record_id='node')",
                        [],
                    )
                })
                .await
                .unwrap();
            assert_eq!(
                store
                    .record(&run.run_id, &write("node", None, false, 0).key)
                    .await,
                Err(StoreError::Corrupt)
            );
        });
    }

    #[test]
    fn deferred_constraint_failure_at_commit_rolls_back_the_entire_decision() {
        actix::System::new().block_on(async {
            let store=SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            let run=seed("run");store.create_run(run.clone()).await.unwrap();
            let lease=store.acquire(&run.run_id,"owner".into(),0,100).await.unwrap();
            store.connection.call(|db|db.execute_batch("CREATE TABLE injected_failure(run_id TEXT REFERENCES runs(run_id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER fail_commit AFTER INSERT ON outbox BEGIN INSERT INTO injected_failure VALUES('missing-run'); END;")).await.unwrap();
            let record=write("node",None,true,42);
            let proposal=transition("accept",vec![record.clone()],1);
            assert_eq!(store.commit(&lease,proposal.clone()).await,Err(StoreError::Database));
            assert_eq!(counts(&store).await,(1,2,2));
            assert_eq!(store.record(&run.run_id,&record.key).await,Err(StoreError::Missing));
            store.connection.call(|db|db.execute_batch("DROP TRIGGER fail_commit; DROP TABLE injected_failure;")).await.unwrap();
            assert_eq!(store.commit(&lease,proposal).await.unwrap().sequence,3);
        });
    }

    #[test]
    fn creation_is_atomic_with_journal_and_outbox_even_when_notification_insert_fails() {
        actix::System::new().block_on(async {
            let store = SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            store.connection.call(|db| db.execute_batch("CREATE TRIGGER fail_outbox BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT,'injected'); END;")).await.unwrap();
            assert_eq!(store.create_run(seed("run")).await, Err(StoreError::Database));
            assert_eq!(counts(&store).await,(0,0,0));
            store.connection.call(|db| db.execute_batch("DROP TRIGGER fail_outbox;")).await.unwrap();
            store.create_run(seed("run")).await.unwrap();
            assert_eq!(counts(&store).await,(1,1,1));
            assert_eq!(store.create_run(seed("run")).await, Err(StoreError::Conflict));
            assert_eq!(counts(&store).await,(1,1,1));
        });
    }

    #[test]
    fn durable_reopen_and_separate_connections_preserve_fenced_ownership() {
        actix::System::new().block_on(async {
            let temporary = TempDb::new();
            let first = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            first.create_run(run.clone()).await.unwrap();
            let old = first
                .acquire(&run.run_id, "coordinator-a".into(), 10, 20)
                .await
                .unwrap();
            first.renew(&old, 11, 30).await.unwrap();
            let second = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            assert_eq!(
                second
                    .acquire(&run.run_id, "coordinator-b".into(), 29, 40)
                    .await,
                Err(StoreError::Fenced)
            );
            let current = second
                .acquire(&run.run_id, "coordinator-b".into(), 30, 40)
                .await
                .unwrap();
            assert_eq!(current.fence(), old.fence() + 1);
            assert_eq!(first.renew(&old, 31, 50).await, Err(StoreError::Fenced));
            // A backwards wall-clock observation cannot move committed time back.
            second.renew(&current, 25, 50).await.unwrap();
            let expected = second.run_header(&run.run_id).await.unwrap();
            assert_eq!(expected.last_time_ms, 30);
            assert_eq!(expected.expires_at_ms, Some(50));
            first.close().await.unwrap();
            second.close().await.unwrap();
            let reopened = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            assert_eq!(reopened.run_header(&run.run_id).await.unwrap(), expected);
            let settings = reopened
                .connection
                .call(|db| -> Result<_, StoreError> {
                    Ok((
                        db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))?,
                        db.pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))?,
                        db.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?,
                    ))
                })
                .await
                .unwrap();
            assert_eq!(settings, ("wal".into(), 2, true));
            reopened.close().await.unwrap();
        });
    }

    #[test]
    fn concurrent_acquisitions_have_one_winner_and_expired_owners_cannot_renew() {
        actix::System::new().block_on(async {
            let temporary = TempDb::new();
            let a = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            let b = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            let run = seed("run");
            a.create_run(run.clone()).await.unwrap();
            let run_a = run.run_id.clone();
            let run_b = run.run_id.clone();
            let a = a.clone();
            let b = b.clone();
            let left = actix::spawn(async move { a.acquire(&run_a, "a".into(), 0, 10).await });
            let right = actix::spawn(async move { b.acquire(&run_b, "b".into(), 0, 10).await });
            let left = left.await.unwrap();
            let right = right.await.unwrap();
            assert_ne!(left.is_ok(), right.is_ok());
            let winner = left.or(right).unwrap();
            let store = SqliteStore::open(temporary.path(), StoreConfig::default())
                .await
                .unwrap();
            assert_eq!(store.renew(&winner, 10, 20).await, Err(StoreError::Fenced));
            assert_eq!(counts(&store).await, (1, 2, 2));
            store.close().await.unwrap();
        });
    }

    #[test]
    fn failed_fence_commit_rolls_back_owner_sequence_and_timestamp_together() {
        actix::System::new().block_on(async {
            let store=SqliteStore::in_memory(StoreConfig::default()).await.unwrap();
            let run=seed("run");
            store.create_run(run.clone()).await.unwrap();
            let original=store.run_header(&run.run_id).await.unwrap();
            store.connection.call(|db| db.execute_batch("CREATE TRIGGER fail_journal BEFORE INSERT ON journal BEGIN SELECT RAISE(ABORT,'injected'); END;")).await.unwrap();
            assert_eq!(store.acquire(&run.run_id,"owner".into(),10,20).await,Err(StoreError::Database));
            assert_eq!(store.run_header(&run.run_id).await.unwrap(),original);
            assert_eq!(counts(&store).await,(1,1,1));
        });
    }

    #[test]
    fn foreign_and_future_databases_are_rejected_without_relabeling() {
        actix::System::new().block_on(async {
            let temporary = TempDb::new();
            let raw = Connection::open(temporary.path()).await.unwrap();
            raw.call(|db| {
                db.execute_batch(
                    "CREATE TABLE unrelated(value TEXT); INSERT INTO unrelated VALUES('keep');",
                )
            })
            .await
            .unwrap();
            assert!(matches!(
                SqliteStore::open(temporary.path(), StoreConfig::default()).await,
                Err(StoreError::Schema)
            ));
            let identity = raw
                .call(|db| db.pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0)))
                .await
                .unwrap();
            assert_eq!(identity, 0);
            raw.close().await.unwrap();
            let future = TempDb::new();
            let store = SqliteStore::open(future.path(), StoreConfig::default())
                .await
                .unwrap();
            store
                .connection
                .call(|db| db.pragma_update(None, "user_version", SCHEMA_VERSION + 1))
                .await
                .unwrap();
            store.close().await.unwrap();
            assert!(matches!(
                SqliteStore::open(future.path(), StoreConfig::default()).await,
                Err(StoreError::Schema)
            ));
        });
    }

    #[test]
    fn incompatible_development_versions_are_rejected_without_migrating_run_authority() {
        actix::System::new().block_on(async {
            for version in 1..SCHEMA_VERSION {
            let temporary=TempDb::new();
            let raw=Connection::open(temporary.path()).await.unwrap();
            let run=seed("legacy");let legacy=run.clone();
            raw.call(move|db|->Result<(),StoreError>{
                db.pragma_update(None,"foreign_keys",true)?;
                db.execute_batch(SCHEMA)?;
                db.pragma_update(None,"application_id",APPLICATION_ID)?;
                db.pragma_update(None,"user_version",version)?;
                let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute("INSERT INTO runs(run_id,fingerprint,root_scope,status,sequence,fence,last_time_ms) VALUES(?1,?2,?3,'running',1,0,0)",params![legacy.run_id.as_str(),legacy.fingerprint.to_string(),legacy.root_scope.to_string()])?;
                let payload=cbor::encode(&Value::Array(vec![Value::Text(legacy.fingerprint.to_string()),Value::Text(legacy.root_scope.to_string())]),&Limits::default())?;
                // Construct the old minimal layout directly: current append_event
                // also maintains projections that this legacy store must not have.
                tx.execute("INSERT INTO journal(run_id,sequence,event_type,record_version,actor,timestamp_ms,causation,payload) VALUES(?1,1,'run_created','0.1','principal',0,'start-request',?2)",params![legacy.run_id.as_str(),payload])?;
                tx.execute("INSERT INTO outbox(run_id,sequence) VALUES(?1,1)",[legacy.run_id.as_str()])?;
                tx.commit()?;Ok(())
            }).await.unwrap();
            assert!(matches!(SqliteStore::open(temporary.path(),StoreConfig::default()).await, Err(StoreError::Schema)));
            let retained=raw.call(|db|->Result<_,StoreError>{
                let version=db.pragma_query_value(None,"user_version",|r|r.get::<_,i64>(0))?;
                let header=db.query_row("SELECT root_scope,status,sequence,fence FROM runs WHERE run_id='legacy'",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?)))?;
                let migrated=db.query_row("SELECT count(*) FROM sqlite_schema WHERE name='graphs' OR name LIKE 'inspection_%'",[],|r|r.get::<_,i64>(0))?;
                let events=db.query_row("SELECT count(*) FROM journal",[],|r|r.get::<_,i64>(0))?;
                Ok((version,header,migrated,events))
            }).await.unwrap();
            assert_eq!(retained,(version,(run.root_scope.to_string(),"running".into(),1,0),0,1));
            raw.close().await.unwrap();
            }
        });
    }
}
