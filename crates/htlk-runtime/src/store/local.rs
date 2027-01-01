//! Durable execution owner, bound once to an independently managed registry.
use super::*;

const APPLICATION: i64 = 0x48544c52;
const SHARED_KEYS_VERSION: i64 = 21;
const RANGE_VERSION: i64 = 22;

#[derive(Clone)]
pub(crate) struct Binding {
    pub(crate) management: String,
    pub(crate) owner: String,
}

/// One SQLite database for all executions of a logical runtime. Clones share
/// one worker. Reopen the original file to resume; never run writable copies.
#[derive(Clone)]
pub struct ExecutionStore(Store);

impl ExecutionStore {
    /// Initialize an empty execution file or verify its existing binding.
    /// No management transaction participates in execution commits.
    ///
    /// # Errors
    /// Rejects foreign files, mismatched namespaces and invalid budgets.
    pub async fn initialize(
        path: impl AsRef<Path>,
        config: StoreConfig,
        data: &DataStore,
    ) -> Result<Self, StoreError> {
        Self::initialize_with_options(path, config, data, SqliteOptions::default()).await
    }

    /// Provisions or verifies a bound execution file with explicit connection budgets.
    ///
    /// # Errors
    /// Rejects foreign files, mismatched namespaces and invalid budgets.
    pub async fn initialize_with_options(
        path: impl AsRef<Path>,
        config: StoreConfig,
        data: &DataStore,
        options: impl Into<SqliteOptions>,
    ) -> Result<Self, StoreError> {
        let options = options.into();
        validate_config(&config, &options.store)?;
        let worker = Connection::open(path, options.store.queue_capacity).await?;
        Self::bind(worker, config, options, Some(data.namespace().to_owned())).await
    }

    /// Recover an existing execution file without contacting management.
    /// Attach its original registry with [`crate::Runtime::with_data_store`]
    /// for registration and new admissions.
    ///
    /// # Errors
    /// Rejects missing, incompatible or unbound files and invalid budgets.
    #[cfg(feature = "sqlite")]
    pub async fn open(path: impl AsRef<Path>, config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_with_options(path, config, SqliteOptions::default()).await
    }

    /// Reopens an existing file offline with explicit connection budgets.
    ///
    /// # Errors
    /// Rejects missing, incompatible or unbound files and invalid budgets.
    #[cfg(feature = "sqlite")]
    pub async fn open_with_options(
        path: impl AsRef<Path>,
        config: StoreConfig,
        options: impl Into<SqliteOptions>,
    ) -> Result<Self, StoreError> {
        let options = options.into();
        validate_config(&config, &options.store)?;
        let path = path.as_ref().to_owned();
        let worker = Connection::start(options.store.queue_capacity, move || {
            db::Connection::existing(&path)
        })
        .await?;
        Self::bind(worker, config, options, None).await
    }

    async fn bind(
        worker: Connection,
        config: StoreConfig,
        options: SqliteOptions,
        expected: Option<String>,
    ) -> Result<Self, StoreError> {
        let setup = schema::sqlite_setup(&config, &options);
        let binding = worker
            .call(move |db| {
                setup(db)?;
                db.stable_execution_plans()?;
                let binding = configure_execution(db, expected.as_deref())?;
                Ok::<_, StoreError>(binding)
            })
            .await
            .map_err(StoreError::from_worker)?;
        let mut store = Store::from_connection(worker, config, options.store);
        store.binding = Some(binding);
        Ok(Self(store))
    }

    /// Stable runtime identifier, shared by every run in this database.
    pub fn owner(&self) -> &str {
        &self
            .0
            .binding
            .as_ref()
            .expect("bound execution store")
            .owner
    }

    /// Drains execution operations and closes this connection and its clones.
    ///
    /// # Errors
    /// Returns a database shutdown failure.
    pub async fn close(self) -> Result<(), StoreError> {
        self.0.close().await
    }
}

impl From<ExecutionStore> for Store {
    fn from(store: ExecutionStore) -> Self {
        store.0
    }
}

impl std::ops::Deref for ExecutionStore {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.0
    }
}

fn configure_execution(
    db: &mut db::Connection,
    expected: Option<&str>,
) -> Result<Binding, StoreError> {
    if expected.is_some() && db.pragma_query_value(None, "page_count", |r| r.get::<_, i64>(0))? == 0
    {
        // A scattered index update logs the whole page. Choose the size
        // before the first schema write, never rebuild a file.
        db.pragma_update(None, "page_size", 2048_i64)?;
    }
    let binding = identity(db, expected)?;
    schema::wal(db)?;
    // Repeatedly dirty index pages can share one main-file write. Keep the
    // target in page bytes on every connection, including older databases.
    // This only changes passive checkpoint cadence. FULL still syncs every
    // commit, and active readers or large transactions may grow the WAL.
    const TARGET: i64 = 16 * 1024 * 1024;
    let page: i64 = db.pragma_query_value(None, "page_size", |r| r.get(0))?;
    if !(512..=65536).contains(&page) {
        return Err(StoreError::Schema);
    }
    db.pragma_update(None, "wal_autocheckpoint", TARGET / page)?;
    Ok(binding)
}

fn identity(db: &mut db::Connection, expected: Option<&str>) -> Result<Binding, StoreError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let selected = layout(&tx, expected)?;
    check_catalog(&tx, selected)?;
    let binding = tx.query_row(
        "SELECT r.namespace,b.management FROM runtime_identity r JOIN execution_binding b
         ON r.singleton=b.singleton WHERE r.singleton=1",
        [],
        |r| {
            Ok(Binding {
                owner: r.get(0)?,
                management: r.get(1)?,
            })
        },
    )?;
    check(&binding, expected)?;
    tx.commit()?;
    db.use_layout(selected)?;
    Ok(binding)
}

fn layout(tx: &db::Transaction<'_>, expected: Option<&str>) -> Result<schema::Layout, StoreError> {
    let app: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    match (app, version, expected) {
        (0, 0, Some(id)) => {
            create(tx, id)?;
            Ok(schema::Layout::Ranges)
        },
        (APPLICATION, SCHEMA_VERSION, _) => Ok(schema::Layout::Separate),
        (APPLICATION, SHARED_KEYS_VERSION, _) => Ok(schema::Layout::Shared),
        (APPLICATION, RANGE_VERSION, _) => Ok(schema::Layout::Ranges),
        _ => Err(StoreError::Schema),
    }
}

fn check_catalog(tx: &db::Transaction<'_>, selected: schema::Layout) -> Result<(), StoreError> {
    let ranged: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='pinned_values' AND type='view')",
        [],
        |r| r.get(0),
    )?;
    if ranged != (selected == schema::Layout::Ranges) {
        return Err(StoreError::Schema);
    }
    let kind = if selected != schema::Layout::Separate {
        "view"
    } else {
        "table"
    };
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='inspection_record_keys' AND type=?1)",
        [kind],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(StoreError::Schema);
    }
    Ok(())
}

fn check(binding: &Binding, expected: Option<&str>) -> Result<(), StoreError> {
    if !data::valid_namespace(&binding.management) || !data::valid_namespace(&binding.owner) {
        return Err(StoreError::Corrupt);
    }
    if expected.is_some_and(|id| id != binding.management) {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

fn create(tx: &db::Transaction<'_>, management: &str) -> Result<(), StoreError> {
    schema::initialize_empty(tx, schema::Layout::Ranges)?;
    tx.pragma_update(None, "user_version", RANGE_VERSION)?;
    tx.execute_batch("DROP TABLE graph_provenance;
        CREATE TABLE execution_binding(singleton INTEGER PRIMARY KEY CHECK(singleton=1),management TEXT NOT NULL) STRICT;")?;
    tx.execute("INSERT INTO execution_binding VALUES(1,?1)", [management])?;
    tx.pragma_update(None, "application_id", APPLICATION)?;
    Ok(())
}

impl Store {
    pub(crate) async fn pin_graph(
        &self,
        fingerprint: Digest,
        graph_id: String,
        bytes: Vec<u8>,
    ) -> Result<(), StoreError> {
        // A larger management/host limit must not create an unreadable
        // recovery dependency on this execution connection.
        if bytes.len() > self.config.limits.max_document_bytes {
            return Err(StoreError::Budget);
        }
        self.connection
            .call(move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                registration::insert_graph(&tx, fingerprint, &graph_id, &bytes)?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
