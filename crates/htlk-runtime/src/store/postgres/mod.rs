//! Native PostgreSQL execution, lifecycle, and bounded cursor handling.

mod client;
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

pub(crate) struct Database {
    client: RefCell<Client>,
    settings: PostgresConfig,
    cursor: Cell<u64>,
    last_insert: Cell<i64>,
    affected_rows: Cell<u64>,
    statements_issued: Cell<u64>,
    started: Cell<Option<Instant>>,
    broken: Cell<bool>,
    cursor_failed: Cell<bool>,
    statements: RefCell<BTreeMap<String, postgres::Statement>>,
    maximum_field_bytes: i64,
    pub(crate) projection: RefCell<crate::store::ProjectionBatch>,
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
        Ok(Self {
            client: RefCell::new(client),
            settings,
            cursor: Cell::new(0),
            last_insert: Cell::new(0),
            affected_rows: Cell::new(0),
            statements_issued: Cell::new(0),
            started: Cell::new(None),
            broken: Cell::new(false),
            cursor_failed: Cell::new(false),
            statements: RefCell::new(BTreeMap::new()),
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
        let result = match mode {
            OperationMode::Read => self.batch("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"),
            OperationMode::Exclusive => self.batch("BEGIN ISOLATION LEVEL READ COMMITTED; SELECT pg_advisory_xact_lock(hashtextextended(current_database() || ':' || current_schema(), 1213484107))"),
            OperationMode::Run(run) => self.batch("BEGIN ISOLATION LEVEL READ COMMITTED; SELECT pg_advisory_xact_lock_shared(hashtextextended(current_database() || ':' || current_schema(), 1213484107))").and_then(|()| {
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
        if success && self.cursor_failed.get() {
            let _ = self.client.borrow_mut().batch_execute("ROLLBACK");
            self.started.set(None);
            return Err(Error::Database);
        }
        let result = if success {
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
        self.deadline()?;
        self.client
            .borrow_mut()
            .batch_execute(sql)
            .map_err(pg_error)
    }

    pub(crate) fn execute(&self, sql: &str, values: Vec<Value>) -> store_db::Result<usize> {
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
        const CHUNK: usize = 64;
        const SQL: &str = "
            WITH wanted AS MATERIALIZED (
                SELECT family, record_id, sha256(record_id) AS record_key, ordinal
                FROM unnest($3::text[], $4::bytea[]) WITH ORDINALITY AS w(family, record_id, ordinal)
            ), existing AS MATERIALIZED (
                SELECT w.ordinal, k.record_number FROM wanted w
                JOIN inspection_record_keys k ON k.run_key = sha256($1::bytea) AND k.run_id = $1
                    AND k.family = w.family AND k.record_key = w.record_key AND k.record_id = w.record_id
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
            JOIN record_heads h ON h.run_key = sha256($1::bytea) AND h.run_id = $1
                AND h.family = w.family AND h.record_key = w.record_key AND h.record_id = w.record_id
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

    pub(crate) fn query_one(&self, sql: &str, values: Vec<Value>) -> store_db::Result<Vec<Value>> {
        self.deadline()?;
        self.statements_issued
            .set(self.statements_issued.get().wrapping_add(1));
        let sql = bounded_projection(&dialect(sql)?, self.maximum_field_bytes)?;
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
        self.deadline()?;
        let sql = bounded_projection(&dialect(sql)?, self.maximum_field_bytes)?;
        let next = self.cursor.get().checked_add(1).ok_or(Error::Invalid)?;
        self.cursor.set(next);
        let name = format!("htlk_cursor_{next}");
        let mut client = self.client.borrow_mut();
        let query = self.prepare(&mut client, &sql)?;
        let statement = client
            .prepare_typed(
                &format!("DECLARE {name} NO SCROLL CURSOR FOR {sql}"),
                query.params(),
            )
            .map_err(pg_error)?;
        let params = parameters(statement.params(), values)?;
        let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|v| &**v).collect();
        client.execute(&statement, &refs).map_err(pg_error)?;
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
        if self.done {
            return Ok(None);
        }
        self.db.deadline()?;
        if self.buffered.is_empty() {
            self.buffered.extend(
                self.db
                    .client
                    .borrow_mut()
                    .query(
                        &format!(
                            "FETCH FORWARD {} FROM {}",
                            self.db.settings.options.fetch_rows, self.name
                        ),
                        &[],
                    )
                    .map_err(pg_error)?,
            );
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
