//! Durable execution owner, bound once to an independently managed registry.
use super::*;

const APPLICATION: i64 = 0x48544c52;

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
                let binding = identity(db, expected.as_deref())?;
                schema::wal(db)?;
                // One demand-paged cache per execution worker, shared by all
                // runs. Keep recently committed checkpoints warm for replies.
                // Negative cache_size is a connection-local target in KiB.
                db.pragma_update(None, "cache_size", -16384_i64)?;
                Ok::<_, StoreError>(binding)
            })
            .await
            .map_err(StoreError::from_worker)?;
        let mut store = Store::from_connection(worker, config, options.store);
        store.binding = Some(binding);
        Ok(Self(store))
    }

    /// Verify that the existing execution file belongs to the selected registry
    /// without creating a new file or changing the binding.
    ///
    /// # Errors
    /// Returns a conflict when the management namespace differs.
    pub fn verify_registry(&self, data: &DataStore) -> Result<(), StoreError> {
        if self.0.binding.as_ref().map(|b| b.management.as_str()) == Some(data.namespace()) {
            Ok(())
        } else {
            Err(StoreError::Conflict)
        }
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

fn identity(db: &mut db::Connection, expected: Option<&str>) -> Result<Binding, StoreError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    layout(&tx, expected)?;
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
    Ok(binding)
}

fn layout(tx: &db::Transaction<'_>, expected: Option<&str>) -> Result<(), StoreError> {
    let app: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    match (app, version, expected) {
        (0, 0, Some(id)) => create(tx, id),
        (APPLICATION, SCHEMA_VERSION, _) => Ok(()),
        _ => Err(StoreError::Schema),
    }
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
    schema::initialize_empty(tx)?;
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
