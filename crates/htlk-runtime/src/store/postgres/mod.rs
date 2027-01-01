//! Native PostgreSQL execution, lifecycle, and bounded cursor handling.

mod checkpoints;
mod client;
pub(super) mod recovery;
mod schema;
mod sql;
mod values;
use crate::{
    store::db::{self as store_db, Error, OperationMode, Value},
    store::worker,
    store::{RecordKey, Store, StoreConfig, StoreError, StoreOptions},
};
use client::{Client, Error as ClientError};
use postgres::types::{ToSql, Type};
use sql::{bounded_projection, dialect};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    fmt,
    ops::Deref,
    sync::OnceLock,
    time::{Duration, Instant},
};
use values::{decode_row, parameters};

struct Layout {
    application: &'static str,
    version: i64,
    sql: &'static str,
}

const COMBINED: Layout = Layout {
    application: "htlk.runtime.postgres",
    version: 7,
    sql: include_str!("../../store_postgres.sql"),
};
const MANAGEMENT: Layout = Layout {
    application: "htlk.data.postgres",
    version: 1,
    sql: include_str!("../data/postgres.sql"),
};

/// Host-selected PostgreSQL connection settings. Debug output omits credentials.
#[derive(Clone)]
pub struct PostgresConfig {
    connection: String,
    /// Dedicated HTLK schema; an ASCII identifier of at most 63 bytes.
    pub schema: String,
    options: PostgresOptions,
    /// Maximum time establishing a server connection.
    pub connect_timeout: Duration,
    /// Maximum time waiting for competing database authority.
    pub lock_timeout: Duration,
    /// Maximum duration of a database statement.
    pub statement_timeout: Duration,
    /// Maximum duration of an admitted storage operation, excluding queue wait.
    pub operation_timeout: Duration,
    max_mcp_ancestry: usize,
}

/// Additional deployment budgets for PostgreSQL connections.
#[derive(Clone, Debug)]
pub struct PostgresOptions {
    /// Deployment ceiling for each database timeout.
    pub max_timeout: Duration,
    /// Prepared statement cache capacity. Zero disables caching.
    pub statement_cache_capacity: usize,
    /// Positive row count for each cursor fetch.
    pub fetch_rows: usize,
}

impl Default for PostgresOptions {
    fn default() -> Self {
        Self {
            max_timeout: Duration::from_secs(300),
            statement_cache_capacity: 256,
            fetch_rows: 16,
        }
    }
}

impl PostgresConfig {
    /// Bounds invocation/scope pairs per MCP ancestry walk, including the
    /// originating invocation. Zero rejects work requiring an ancestry walk.
    pub fn with_max_mcp_ancestry(mut self, maximum: usize) -> Self {
        self.max_mcp_ancestry = maximum;
        self
    }

    /// Selects connection budgets checked by store initialization and opening.
    pub fn with_options(mut self, options: PostgresOptions) -> Self {
        self.options = options;
        self
    }

    /// Creates explicit connection settings. Use `sslmode=disable` only for an
    /// intentionally unencrypted connection; the default requires verified TLS.
    pub fn new(connection: impl Into<String>) -> Self {
        Self {
            connection: connection.into(),
            schema: "htlk".into(),
            options: PostgresOptions::default(),
            connect_timeout: Duration::from_secs(5),
            lock_timeout: Duration::from_secs(5),
            statement_timeout: Duration::from_secs(30),
            operation_timeout: Duration::from_secs(60),
            max_mcp_ancestry: super::DEFAULT_MCP_ANCESTRY,
        }
    }

    fn validate(&self) -> Result<(), StoreError> {
        if self.options.fetch_rows == 0
            || self.options.fetch_rows > i64::MAX as usize
            || self.schema.is_empty()
            || self.schema.len() > 63
            || !self
                .schema
                .bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
            || !self.valid_timeouts()
        {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }

    fn valid_timeouts(&self) -> bool {
        ![
            self.connect_timeout,
            self.lock_timeout,
            self.statement_timeout,
            self.operation_timeout,
        ]
        .iter()
        .any(|d| {
            d.as_millis() == 0 || *d > self.options.max_timeout || d.as_millis() > i32::MAX as u128
        })
    }
}

impl fmt::Debug for PostgresConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresConfig")
            .field("connection", &"[redacted]")
            .field("schema", &self.schema)
            .finish_non_exhaustive()
    }
}

/// Asynchronous PostgreSQL store backed by native tables and a bounded worker.
/// Clones share one connection; separately opened handles coordinate in PostgreSQL.
/// A COMMIT warning returns [`StoreError::CommitUnknown`] and invalidates the
/// connection. Receipts, including recovered receipts, do not certify a deployment's
/// replication policy or permission to resume protected writes after redundancy loss.
#[derive(Clone)]
pub struct PostgresStore(Store);

impl PostgresStore {
    /// Initializes an empty dedicated schema or opens its current recognized layout.
    /// Unrecognized nonempty schemas are never relabeled, migrated, or deleted.
    ///
    /// # Errors
    /// Returns invalid settings, incompatible schema, connection, or database failure.
    /// [`StoreError::CommitUnknown`] can leave a complete initialized schema;
    /// reopen recognized state to reconcile, without assuming initialization rolled back.
    pub async fn initialize(
        settings: PostgresConfig,
        config: StoreConfig,
    ) -> Result<Self, StoreError> {
        Self::initialize_with_options(settings, config, StoreOptions::default()).await
    }

    /// Uses explicit store budgets when calling [`Self::initialize`].
    ///
    /// # Errors
    /// Returns configuration, connection or schema errors.
    pub async fn initialize_with_options(
        settings: PostgresConfig,
        config: StoreConfig,
        options: StoreOptions,
    ) -> Result<Self, StoreError> {
        Self::connect(settings, config, options, true, &COMBINED).await
    }

    /// Opens an existing recognized schema without creating database objects.
    ///
    /// # Errors
    /// Returns invalid settings, missing/incompatible schema, or database failure,
    /// including [`StoreError::CommitUnknown`] during the opening transaction.
    pub async fn open(settings: PostgresConfig, config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_with_options(settings, config, StoreOptions::default()).await
    }

    /// Uses explicit store budgets when calling [`Self::open`].
    ///
    /// # Errors
    /// Returns configuration, connection or schema errors.
    pub async fn open_with_options(
        settings: PostgresConfig,
        config: StoreConfig,
        options: StoreOptions,
    ) -> Result<Self, StoreError> {
        Self::connect(settings, config, options, false, &COMBINED).await
    }

    async fn connect(
        settings: PostgresConfig,
        config: StoreConfig,
        options: StoreOptions,
        initialize: bool,
        layout: &'static Layout,
    ) -> Result<Self, StoreError> {
        settings.validate()?;
        super::validate_config(&config, &options)?;
        let maximum =
            i64::try_from(config.limits.max_document_bytes).map_err(StoreError::invalid)?;
        let connection = worker::Connection::start(options.queue_capacity, move || {
            Database::connect(settings, initialize, maximum, layout)
                .map(|db| store_db::Connection::Postgres(Box::new(db)))
        })
        .await?;
        Ok(Self(Store::from_connection(connection, config, options)))
    }

    /// Drains queued work and closes this connection and its clones.
    ///
    /// # Errors
    /// Returns a worker shutdown failure.
    pub async fn close(self) -> Result<(), StoreError> {
        self.0.close().await
    }
}

impl super::DataStore {
    /// Initialize an empty PostgreSQL management schema or open an existing
    /// matching schema. The server must satisfy the usual durability checks.
    ///
    /// # Errors
    /// Returns configuration, layout, connectivity or commit errors.
    pub async fn initialize_postgres(
        settings: PostgresConfig,
        config: StoreConfig,
    ) -> Result<Self, StoreError> {
        Self::initialize_postgres_with_options(settings, config, StoreOptions::default()).await
    }

    /// Initializes management using the supplied queue and read budgets.
    ///
    /// # Errors
    /// Returns configuration, layout, connectivity or commit errors.
    pub async fn initialize_postgres_with_options(
        settings: PostgresConfig,
        config: StoreConfig,
        options: StoreOptions,
    ) -> Result<Self, StoreError> {
        Self::postgres(settings, config, options, true).await
    }

    /// Connect without creating a missing management schema.
    ///
    /// # Errors
    /// Returns configuration, layout, connectivity or commit errors.
    pub async fn open_postgres(
        settings: PostgresConfig,
        config: StoreConfig,
    ) -> Result<Self, StoreError> {
        Self::open_postgres_with_options(settings, config, StoreOptions::default()).await
    }

    /// Opens existing management state using the supplied queue and read budgets.
    ///
    /// # Errors
    /// Returns configuration, layout, connectivity or commit errors.
    pub async fn open_postgres_with_options(
        settings: PostgresConfig,
        config: StoreConfig,
        options: StoreOptions,
    ) -> Result<Self, StoreError> {
        Self::postgres(settings, config, options, false).await
    }

    async fn postgres(
        settings: PostgresConfig,
        config: StoreConfig,
        options: StoreOptions,
        initialize: bool,
    ) -> Result<Self, StoreError> {
        let store =
            PostgresStore::connect(settings, config, options, initialize, &MANAGEMENT).await?;
        Self::from_registry(store.0).await
    }
}

impl Deref for PostgresStore {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.0
    }
}

impl From<PostgresStore> for Store {
    fn from(store: PostgresStore) -> Self {
        store.0
    }
}

pub(crate) struct PureRow<'a> {
    pub actor: &'a [u8],
    pub causation: &'a [u8],
    pub command: &'a [u8],
    pub payload: &'a [u8],
}

pub(crate) struct Database {
    client: RefCell<Client>,
    settings: PostgresConfig,
    cursor: Cell<u64>,
    last_insert: Cell<i64>,
    affected_rows: Cell<u64>,
    statements_issued: Cell<u64>,
    started: Cell<Option<Instant>>,
    broken: Cell<bool>,
    read_only: Cell<bool>,
    point_read: Cell<Option<u64>>,
    cursor_failed: Cell<bool>,
    statements: RefCell<BTreeMap<String, postgres::Statement>>,
    projections: RefCell<BTreeMap<String, String>>,
    maximum_field_bytes: i64,
    pub(crate) projection: RefCell<crate::store::ProjectionBatch>,
}

type RetainedValue = (bool, Option<i64>, Option<Vec<u8>>);

pub(super) struct ArtifactEvidence {
    pub value: Option<Vec<u8>>,
    pub invocation: Option<Vec<u8>>,
}

impl Database {
    pub(super) fn max_mcp_ancestry(&self) -> usize {
        self.settings.max_mcp_ancestry
    }

    fn connect(
        settings: PostgresConfig,
        initialize: bool,
        maximum_field_bytes: i64,
        layout: &Layout,
    ) -> store_db::Result<Self> {
        let client = schema::open(&settings, initialize, layout)?;
        // Point reads use PostgreSQL's implicit one-statement transaction.
        // Keep the same isolation and server-enforced read-only guarantees.
        client.batch_execute("SET default_transaction_read_only = on; SET default_transaction_isolation = 'repeatable read'").map_err(pg_error)?;
        Ok(Self {
            client: RefCell::new(client),
            settings,
            cursor: Cell::new(0),
            last_insert: Cell::new(0),
            affected_rows: Cell::new(0),
            statements_issued: Cell::new(0),
            started: Cell::new(None),
            broken: Cell::new(false),
            read_only: Cell::new(false),
            point_read: Cell::new(None),
            cursor_failed: Cell::new(false),
            statements: RefCell::new(BTreeMap::new()),
            projections: RefCell::default(),
            maximum_field_bytes,
            projection: Default::default(),
        })
    }

    pub(crate) fn begin(&self, mode: OperationMode) -> store_db::Result<()> {
        if self.broken.get() {
            return Err(Error::Database);
        }
        self.started.set(Some(Instant::now()));
        self.client
            .borrow()
            .set_deadline(Some(Instant::now() + self.settings.operation_timeout));
        self.cursor_failed.set(false);
        self.read_only.set(matches!(
            mode,
            OperationMode::Read | OperationMode::PointRead
        ));
        self.point_read.set(None);
        let result = match mode {
            OperationMode::PointRead => {
                self.point_read.set(Some(self.statements_issued.get()));
                Ok(())
            },
            OperationMode::Read => self.batch("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"),
            OperationMode::Exclusive => self.batch("BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE; SELECT pg_advisory_xact_lock(hashtextextended(current_database() || ':' || current_schema(), 1213484107))"),
            OperationMode::Run(run) => self.batch("BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE; SELECT pg_advisory_xact_lock_shared(hashtextextended(current_database() || ':' || current_schema(), 1213484107))").and_then(|()| {
                 // The two-int advisory lock space is distinct from the bigint
                 // schema gate. Hash collisions only serialize unrelated runs.
                 // A receipt-only retry must not generate WAL by locking a row.
                 self.query_one(
                     "SELECT 1::bigint FROM pg_advisory_xact_lock(hashtext(current_database() || ':' || current_schema()), hashtext(encode(?1::bytea,'hex')))",
                     vec![Value::Blob(run.into_bytes())],
                 ).map(|_| ())
            }),
        };
        if let Err(error) = result {
            let _ = self.client.borrow_mut().batch_execute("ROLLBACK");
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn finish(&self, success: bool) -> store_db::Result<()> {
        if let Some(before) = self.point_read.take() {
            self.started.set(None);
            if success && self.statements_issued.get() != before.wrapping_add(1) {
                return Err(Error::Invalid);
            }
            return Ok(());
        }
        if success && self.cursor_failed.get() {
            let _ = self.client.borrow_mut().batch_execute("ROLLBACK");
            self.started.set(None);
            return Err(Error::Database);
        }
        self.finish_transaction(success)
    }

    fn finish_transaction(&self, success: bool) -> store_db::Result<()> {
        // A read-only transaction never publishes state. Roll it back and
        // wait for the server response. Only writers need the extra protocol
        // fence before COMMIT to attribute late warnings correctly.
        let result = if success && !self.read_only.get() {
            self.client.borrow().commit()
        } else {
            self.client.borrow().batch_execute("ROLLBACK")
        };
        self.started.set(None);
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let unknown = success && !error.known_commit_rollback();
                if unknown || self.client.borrow_mut().batch_execute("ROLLBACK").is_err() {
                    self.broken.set(true);
                }
                if unknown {
                    Err(Error::CommitUnknown)
                } else {
                    Err(pg_error(error))
                }
            },
        }
    }

    fn deadline(&self) -> store_db::Result<()> {
        if self
            .started
            .get()
            .is_some_and(|at| at.elapsed() >= self.settings.operation_timeout)
        {
            Err(Error::Database)
        } else {
            Ok(())
        }
    }

    pub(crate) fn batch(&self, sql: &str) -> store_db::Result<()> {
        if self.point_read.get().is_some() {
            return Err(Error::Invalid);
        }
        self.deadline()?;
        self.client
            .borrow_mut()
            .batch_execute(sql)
            .map_err(pg_error)
    }

    pub(crate) fn execute(&self, sql: &str, values: Vec<Value>) -> store_db::Result<usize> {
        if self.point_read.get().is_some() {
            return Err(Error::Invalid);
        }
        self.deadline()?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let mut sql = dialect(sql)?;
        let ordinal = [
            ("INSERT INTO mcp_epochs(", "epoch"),
            ("INSERT INTO inspection_runs(", "run_number"),
            ("INSERT INTO inspection_record_keys(", "record_number"),
        ]
        .into_iter()
        .find_map(|(prefix, field)| sql.starts_with(prefix).then_some(field));
        if let Some(field) = ordinal {
            sql.push_str(" RETURNING ");
            sql.push_str(field);
        }
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, &sql)?;
        let params = parameters(statement.params(), values)?;
        let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|v| &**v).collect();
        if ordinal.is_some() {
            let row = client.query_one(&statement, &refs).map_err(pg_error)?;
            self.last_insert.set(row.get(0));
            self.affected_rows
                .set(self.affected_rows.get().saturating_add(1));
            Ok(1)
        } else {
            let count = client.execute(&statement, &refs).map_err(pg_error)?;
            self.affected_rows
                .set(self.affected_rows.get().saturating_add(count));
            usize::try_from(count).map_err(|_| Error::Invalid)
        }
    }

    // Project the common successful case together. Parameters come from
    // canonical metadata, never from the derived producer index. All key
    // comparisons include the preimage. The caller checks the returned CBOR.
    pub(super) fn artifact_evidence(
        &self,
        run: &str,
        metadata: &crate::artifact::ArtifactMetadata,
        slot: (&str, String, i64, &str),
        recovery: bool,
    ) -> store_db::Result<Option<ArtifactEvidence>> {
        const SQL: &str = "SELECT CASE WHEN $10 THEN htlk_field(b.value_bytes,$11) END,
                  htlk_field(i.payload,$11)
            FROM value_blobs b
            LEFT JOIN records i ON $4='node_output' AND i.family='invocation'
                 AND i.run_key=sha256($1::bytea) AND i.run_id=$1
                 AND i.record_key=sha256($5::bytea) AND i.record_id=$5 AND i.final=1
            WHERE b.blob_digest=$2 AND EXISTS (SELECT FROM graphs WHERE fingerprint=$3)
              AND ($4='run_input' OR i.payload IS NOT NULL)
              AND NOT EXISTS (SELECT FROM unnest($9::bytea[]) w(id)
                WHERE (SELECT true FROM records a WHERE a.family='artifact'
                  AND a.record_key=sha256(w.id) AND a.record_id=w.id AND a.final=1 LIMIT 1) IS NOT TRUE)
              AND (NOT $10 OR (
                NOT EXISTS (SELECT FROM records t WHERE t.family='tombstone'
                    AND t.record_key=sha256(htlk_utf8($8)) AND t.record_id=htlk_utf8($8))
                AND EXISTS (SELECT FROM artifact_producers p WHERE p.artifact_id=$8
                    AND p.run_id=$1 AND p.producer_kind=$4 AND p.producer_id=$5
                    AND p.extension_number=$6 AND p.port=$7)))";
        let (kind, producer, extension, port) = slot;
        let parents: Vec<_> = metadata
            .input_artifact_ids()
            .iter()
            .map(|p| p.to_string().into_bytes())
            .collect();
        self.deadline()?;
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, SQL)?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let Some(row) = client
            .query_opt(
                &statement,
                &[
                    &run.as_bytes(),
                    &metadata.storage_reference().to_string(),
                    &metadata.validation_profile().to_string(),
                    &kind,
                    &producer.as_bytes(),
                    &extension,
                    &port.as_bytes(),
                    &metadata.artifact_id().to_string(),
                    &parents,
                    &recovery,
                    &self.maximum_field_bytes,
                ],
            )
            .map_err(pg_error)?
        else {
            return Ok(None);
        };
        Ok(Some(ArtifactEvidence {
            value: row.try_get(0).map_err(pg_error)?,
            invocation: row.try_get(1).map_err(pg_error)?,
        }))
    }

    // Gate the lookup on a live, valid namespace and clock. A left join
    // distinguishes a missing historical record from an invalid pin. Never
    // fetch a value blob. The caller decodes the original canonical payload.
    pub(super) fn pinned_record(
        &self,
        namespace: &str,
        position: i64,
        run: &str,
        key: &RecordKey,
    ) -> store_db::Result<(i64, i64, bool, Vec<u8>)> {
        const SQL: &str = "WITH pin AS MATERIALIZED (
            SELECT htlk_field(i.namespace,$6::bigint) AS ns, c.position AS latest
            FROM runtime_identity i CROSS JOIN inspection_clock c
            WHERE i.singleton=1 AND c.singleton=1
        ) SELECT pin.ns,pin.latest,r.record_number,r.revision,r.final,htlk_field(r.payload,$6)
        FROM pin LEFT JOIN LATERAL (
            SELECT k.record_number,v.revision,v.final,p.payload
            FROM inspection_record_keys k JOIN inspection_changes v USING(record_number)
            LEFT JOIN checkpoint_payloads p USING(payload_digest)
            WHERE pin.ns=$1 AND $2::bigint BETWEEN 0 AND pin.latest
                AND k.run_key=sha256($3::bytea) AND k.run_id=$3 AND k.family=$4
                AND k.record_key=sha256($5::bytea) AND k.record_id=$5 AND v.position<=$2
            ORDER BY v.position DESC LIMIT 1
        ) r ON true";
        self.deadline()?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, SQL)?;
        let row = client
            .query_opt(
                &statement,
                &[
                    &namespace,
                    &position,
                    &run.as_bytes(),
                    &key.family.as_str(),
                    &key.id.as_bytes(),
                    &self.maximum_field_bytes,
                ],
            )
            .map_err(pg_error)?
            .ok_or(Error::Missing)?;
        Self::validate_pin(&row, namespace, position)?;
        Self::read_pinned(&row)
    }

    fn validate_pin(row: &postgres::Row, namespace: &str, position: i64) -> store_db::Result<()> {
        let ns: &str = row.try_get(0).map_err(pg_error)?;
        let latest: i64 = row.try_get(1).map_err(pg_error)?;
        if ns.len() != 32 || !ns.bytes().all(|b| b.is_ascii_hexdigit()) || latest < 0 {
            return Err(Error::Corrupt);
        }
        if ns != namespace || position < 0 || position > latest {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn read_pinned(row: &postgres::Row) -> store_db::Result<(i64, i64, bool, Vec<u8>)> {
        let number = row
            .try_get::<_, Option<i64>>(2)
            .map_err(pg_error)?
            .ok_or(Error::Missing)?;
        let closed: i64 = row.try_get(4).map_err(pg_error)?;
        if !matches!(closed, 0 | 1) {
            return Err(Error::Corrupt);
        }
        Ok((
            number,
            row.try_get(3).map_err(pg_error)?,
            closed == 1,
            row.try_get(5).map_err(pg_error)?,
        ))
    }

    /// A single snapshot projects bytes only for live values within both
    /// ceilings. A tombstone still needs full validation by the caller.
    pub(crate) fn retained_value(
        &self,
        id: &str,
        digest: &str,
        cap: usize,
    ) -> store_db::Result<RetainedValue> {
        const SQL: &str = "SELECT expired, octet_length(b.value_bytes)::bigint,
            CASE WHEN NOT expired AND octet_length(b.value_bytes) <= $3::bigint
                 THEN b.value_bytes END
            FROM (SELECT EXISTS (SELECT 1 FROM records WHERE family='tombstone'
                AND record_key=sha256($1::bytea) AND record_id=$1) AS expired) t
            LEFT JOIN value_blobs b ON b.blob_digest=$2";
        self.deadline()?;
        let cap = i64::try_from(cap)
            .map_err(|_| Error::Invalid)?
            .min(self.maximum_field_bytes);
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, SQL)?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let row = client
            .query_one(&statement, &[&id.as_bytes(), &digest, &cap])
            .map_err(pg_error)?;
        Ok((
            row.try_get(0).map_err(pg_error)?,
            row.try_get(1).map_err(pg_error)?,
            row.try_get(2).map_err(pg_error)?,
        ))
    }

    /// All run writers hold the same transactional fence. A positive probe
    /// falls back to exact, ordered receipt and request-digest validation.
    pub(crate) fn has_receipts(&self, run: &str, commands: &[&[u8]]) -> store_db::Result<bool> {
        const PROBE: &str = "SELECT EXISTS (
          SELECT 1 FROM unnest($2::bytea[]) AS w(id)
          WHERE (SELECT true FROM commands c WHERE c.run_key=sha256($1::bytea)
              AND c.run_id=$1 AND c.command_key=sha256(w.id) AND c.command_id=w.id LIMIT 1)
             OR (SELECT true FROM journal j WHERE j.pure_receipt=1 AND j.run_key=sha256($1)
              AND j.run_id=$1 AND sha256(j.command_id)=sha256(w.id) AND j.command_id=w.id LIMIT 1)
        )";
        self.deadline()?;
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, PROBE)?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let row = client
            .query_one(&statement, &[&run.as_bytes(), &commands])
            .map_err(pg_error)?;
        row.try_get(0).map_err(pg_error)
    }

    pub(crate) fn insert_pure_journal(
        &self,
        run: &str,
        before: i64,
        now: i64,
        rows: &[PureRow<'_>],
    ) -> store_db::Result<()> {
        const SQL: &str = "
          INSERT INTO journal(run_id,sequence,event_type,record_version,actor,timestamp_ms,causation,command_id,payload,pure_receipt)
          SELECT $1, $2::bigint + ordinal, 'records_committed','0.1',actor,$3,causation,command_id,payload,1
          FROM unnest($4::bytea[], $5::bytea[], $6::bytea[], $7::bytea[]) WITH ORDINALITY
             AS events(actor,causation,command_id,payload,ordinal) ORDER BY ordinal";
        let actors: Vec<_> = rows.iter().map(|r| r.actor).collect();
        let causes: Vec<_> = rows.iter().map(|r| r.causation).collect();
        let commands: Vec<_> = rows.iter().map(|r| r.command).collect();
        let payloads: Vec<_> = rows.iter().map(|r| r.payload).collect();
        self.deadline()?;
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, SQL)?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let n = client
            .execute(
                &statement,
                &[
                    &run.as_bytes(),
                    &before,
                    &now,
                    &actors,
                    &causes,
                    &commands,
                    &payloads,
                ],
            )
            .map_err(pg_error)?;
        if n != rows.len() as u64 {
            return Err(Error::Database);
        }
        self.affected_rows
            .set(self.affected_rows.get().saturating_add(n));
        Ok(())
    }

    pub(crate) fn affected_rows(&self) -> u64 {
        self.affected_rows.get()
    }

    pub(crate) fn statements_issued(&self) -> u64 {
        self.statements_issued.get()
    }

    pub(crate) fn project_records(
        &self,
        run: &str,
        position: i64,
        run_number: i64,
        sequence: i64,
        keys: &[RecordKey],
    ) -> store_db::Result<()> {
        // Keep one statement shape and bound each server request. Both inserts
        // assign ordinals in the order of the original deduplicated keys.
        // OFFSET 0 keeps the lateral lookups parameterized by the bounded
        // wanted list even after PostgreSQL switches to a generic plan.
        const CHUNK: usize = 64;
        const SQL: &str = "
            WITH wanted AS MATERIALIZED (
                SELECT family, record_id, sha256(record_id) AS record_key, ordinal
                FROM unnest($3::text[], $4::bytea[]) WITH ORDINALITY AS w(family, record_id, ordinal)
            ), existing AS MATERIALIZED (
                SELECT w.ordinal, k.record_number FROM wanted w
                CROSS JOIN LATERAL (
                    SELECT record_number FROM inspection_record_keys
                    WHERE run_key = sha256($1::bytea) AND run_id = $1
                        AND family = w.family AND record_key = w.record_key AND record_id = w.record_id
                    OFFSET 0
                ) k
            ), added AS (
                INSERT INTO inspection_record_keys(run_id, family, record_id, created_position)
                SELECT $1, w.family, w.record_id, $2 FROM wanted w
                WHERE NOT EXISTS (SELECT 1 FROM existing e WHERE e.ordinal = w.ordinal)
                ORDER BY w.ordinal
                RETURNING family, record_id, record_key, record_number
            ), resolved AS (
                SELECT ordinal, record_number FROM existing
                UNION ALL
                SELECT w.ordinal, a.record_number FROM wanted w JOIN added a
                    ON a.family = w.family AND a.record_key = w.record_key AND a.record_id = w.record_id
            )
            INSERT INTO inspection_changes(record_number, position, run_number, sequence, revision, final, payload_digest)
            SELECT r.record_number, $2, $5, $6, h.revision, h.final, h.payload_digest
            FROM wanted w JOIN resolved r USING (ordinal)
            CROSS JOIN LATERAL (
                SELECT revision, final, payload_digest FROM record_heads
                WHERE run_key = sha256($1::bytea) AND run_id = $1
                    AND family = w.family AND record_key = w.record_key AND record_id = w.record_id
                OFFSET 0
            ) h
            ORDER BY w.ordinal";
        for chunk in keys.chunks(CHUNK) {
            self.deadline()?;
            let families: Vec<_> = chunk.iter().map(|key| key.family.as_str()).collect();
            let ids: Vec<_> = chunk.iter().map(|key| key.id.as_bytes()).collect();
            let mut client = self.client.borrow_mut();
            let statement = self.prepare(&mut client, SQL)?;
            self.statements_issued
                .set(self.statements_issued.get().wrapping_add(1));
            let count = client
                .execute(
                    &statement,
                    &[
                        &run.as_bytes(),
                        &position,
                        &families,
                        &ids,
                        &run_number,
                        &sequence,
                    ],
                )
                .map_err(pg_error)?;
            if count != chunk.len() as u64 {
                return Err(Error::Database);
            }
            self.affected_rows
                .set(self.affected_rows.get().saturating_add(count));
        }
        Ok(())
    }

    pub(crate) fn last_insert_id(&self) -> i64 {
        self.last_insert.get()
    }

    fn prepare(&self, client: &mut Client, sql: &str) -> store_db::Result<postgres::Statement> {
        if let Some(statement) = self.statements.borrow().get(sql) {
            return Ok(statement.clone());
        }
        let statement = client.prepare(sql).map_err(pg_error)?;
        let mut statements = self.statements.borrow_mut();
        if self.settings.options.statement_cache_capacity == 0 {
            return Ok(statement);
        }
        if statements.len() >= self.settings.options.statement_cache_capacity {
            statements.clear();
        }
        statements.insert(sql.into(), statement.clone());
        Ok(statement)
    }

    // Translation depends only on the store's closed SQL vocabulary and this
    // connection's immutable field bound. No parameters or rows are retained.
    fn projection_sql(&self, sql: &str) -> store_db::Result<String> {
        let capacity = self.settings.options.statement_cache_capacity.min(128);
        if let Some(translated) = self.projections.borrow().get(sql) {
            return Ok(translated.clone());
        }
        let translated = bounded_projection(&dialect(sql)?, self.maximum_field_bytes)?;
        if capacity != 0 && sql.len() <= 4096 && translated.len() <= 8192 {
            let mut projections = self.projections.borrow_mut();
            if projections.len() >= capacity {
                projections.clear();
            }
            projections.insert(sql.to_owned(), translated.clone());
        }
        Ok(translated)
    }

    pub(crate) fn query_one(&self, sql: &str, values: Vec<Value>) -> store_db::Result<Vec<Value>> {
        self.deadline()?;
        if let Some(before) = self.point_read.get()
            && (before != self.statements_issued.get() || !sql.starts_with("SELECT "))
        {
            return Err(Error::Invalid);
        }
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let sql = self.projection_sql(sql)?;
        let mut client = self.client.borrow_mut();
        let statement = self.prepare(&mut client, &sql)?;
        let params = parameters(statement.params(), values)?;
        let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|v| &**v).collect();
        let row = client
            .query_opt(&statement, &refs)
            .map_err(pg_error)?
            .ok_or(Error::Missing)?;
        decode_row(&row)
    }

    pub(crate) fn rows(&self, sql: &str, values: Vec<Value>) -> store_db::Result<Cursor<'_>> {
        if self.point_read.get().is_some() {
            return Err(Error::Invalid);
        }
        self.deadline()?;
        let sql = self.projection_sql(sql)?;
        let next = self.cursor.get().checked_add(1).ok_or(Error::Invalid)?;
        self.cursor.set(next);
        let name = format!("htlk_cursor_{next}");
        let mut client = self.client.borrow_mut();
        let query = self.prepare(&mut client, &sql)?;
        let params = parameters(query.params(), values)?;
        let refs: Vec<_> = params
            .iter()
            .map(|v| &**v)
            .zip(query.params().iter().cloned())
            .collect();
        client
            .query_typed(&format!("DECLARE {name} NO SCROLL CURSOR FOR {sql}"), &refs)
            .map_err(pg_error)?;
        Ok(Cursor {
            db: self,
            name,
            done: false,
            buffered: VecDeque::new(),
        })
    }
}

pub(crate) struct Cursor<'a> {
    db: &'a Database,
    name: String,
    done: bool,
    buffered: VecDeque<postgres::Row>,
}

impl Cursor<'_> {
    pub(crate) fn next(&mut self) -> store_db::Result<Option<Vec<Value>>> {
        if self.done && self.buffered.is_empty() {
            return Ok(None);
        }
        self.db.deadline()?;
        if self.buffered.is_empty() {
            self.buffered.extend(
                self.db
                    .client
                    .borrow_mut()
                    .query_typed(
                        &format!(
                            "FETCH FORWARD {} FROM {}",
                            self.db.settings.options.fetch_rows, self.name
                        ),
                        &[],
                    )
                    .map_err(pg_error)?,
            );
            // A short forward fetch has reached the end of this cursor.
            self.done = self.buffered.len() < self.db.settings.options.fetch_rows;
        }
        let Some(row) = self.buffered.pop_front() else {
            self.done = true;
            return Ok(None);
        };
        decode_row(&row).map(Some)
    }
}

impl Drop for Cursor<'_> {
    fn drop(&mut self) {
        if self
            .db
            .client
            .borrow_mut()
            .batch_execute(&format!("CLOSE {}", self.name))
            .is_err()
        {
            self.db.cursor_failed.set(true);
        }
    }
}

fn pg_error(error: impl Into<ClientError>) -> Error {
    match error.into() {
        ClientError::Protocol(error) if error.code().is_some_and(|code| code.code() == "HT001") => {
            Error::Corrupt
        },
        ClientError::Protocol(error) if error.code().is_some_and(|code| code.code() == "22001") => {
            Error::Invalid
        },
        _ => Error::Database,
    }
}

fn commit_error(error: ClientError) -> Error {
    if error.known_commit_rollback() {
        pg_error(error)
    } else {
        Error::CommitUnknown
    }
}

#[cfg(test)]
mod tests;
