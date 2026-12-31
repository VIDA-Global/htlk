//! Management data. Reuse the relational worker and registration transactions
//! privately; this handle deliberately cannot be converted into a run store.
use super::*;
mod reporting;
mod routing;
pub use reporting::RunSummary;

const APPLICATION: i64 = 0x48544c44;
const VERSION: i64 = 1;
const LAYOUT: &str = include_str!("sqlite.sql");

/// A shared registration, routing and reporting domain. Its identity survives
/// reopen. Always use a separate file or schema from execution state.
#[derive(Clone)]
pub struct DataStore {
    pub(crate) registry: Store,
    namespace: String,
}

impl DataStore {
    /// Open or initialize a dedicated SQLite management file with WAL and FULL
    /// synchronization. Refuse an execution file or an unknown layout.
    ///
    /// # Errors
    /// Returns invalid budgets, database, schema or identity errors.
    pub async fn open_sqlite(
        path: impl AsRef<Path>,
        config: StoreConfig,
    ) -> Result<Self, StoreError> {
        Self::open_sqlite_with_options(path, config, SqliteOptions::default()).await
    }

    /// Opens or initializes management with independent store and SQLite budgets.
    ///
    /// # Errors
    /// Returns invalid budgets, database, schema or identity errors.
    pub async fn open_sqlite_with_options(
        path: impl AsRef<Path>,
        config: StoreConfig,
        options: impl Into<SqliteOptions>,
    ) -> Result<Self, StoreError> {
        let options = options.into();
        validate_config(&config, &options.store)?;
        let worker = Connection::open(path, options.store.queue_capacity).await?;
        let setup = schema::sqlite_setup(&config, &options);
        worker
            .call(move |db| {
                setup(db)?;
                initialize(db)?;
                schema::wal(db)
            })
            .await
            .map_err(StoreError::from_worker)?;
        Self::from_registry(Store::from_connection(worker, config, options.store)).await
    }

    pub(super) async fn from_registry(registry: Store) -> Result<Self, StoreError> {
        let namespace: String = registry
            .connection
            .read(|db| {
                db.query_row(
                    "SELECT namespace FROM data_identity WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
            })
            .await?;
        if !valid_namespace(&namespace) {
            return Err(StoreError::Corrupt);
        }
        Ok(Self { registry, namespace })
    }

    /// Persistent management identity, independent of connection settings.
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Configuration bounding registration and reporting reads.
    pub fn config(&self) -> &StoreConfig {
        self.registry.config()
    }

    /// Connection-local deployment budgets for management operations.
    pub fn options(&self) -> &StoreOptions {
        self.registry.options()
    }

    /// Connection-local management writes, counted separately from execution.
    pub fn write_metrics(&self) -> StoreWriteMetrics {
        self.registry.write_metrics()
    }

    /// Drain operations and close all clones of this management connection.
    ///
    /// # Errors
    /// Returns a database close failure.
    pub async fn close(self) -> Result<(), StoreError> {
        self.registry.close().await
    }
}

pub(super) fn valid_namespace(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn initialize(db: &mut db::Connection) -> Result<(), StoreError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let app: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    match (app, version) {
        (0, 0) => create(&tx)?,
        (APPLICATION, VERSION) => {},
        _ => return Err(StoreError::Schema),
    }
    tx.commit()?;
    Ok(())
}

fn create(tx: &db::Transaction<'_>) -> Result<(), StoreError> {
    let count: i64 = tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
    if count != 0 {
        return Err(StoreError::Schema);
    }
    tx.execute_batch(REGISTRATION_SCHEMA)?;
    tx.execute_batch(LAYOUT)?;
    tx.pragma_update(None, "application_id", APPLICATION)?;
    tx.pragma_update(None, "user_version", VERSION)?;
    Ok(())
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
