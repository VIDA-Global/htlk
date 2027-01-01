//! Initialize empty SQLite databases under write authority before enabling WAL.
use super::*;

impl Store {
    pub(super) async fn initialize(
        connection: Connection,
        config: StoreConfig,
        options: SqliteOptions,
        memory: bool,
    ) -> Result<Self, StoreError> {
        let setup = sqlite_setup(&config, &options);
        connection
            .call(move |db| -> Result<(), StoreError> {
                setup(db)?;
                schema(db)?;
                if !memory {
                    wal(db)?;
                }
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)?;
        Ok(Self::from_connection(connection, config, options.store))
    }
}

pub(super) fn sqlite_setup(
    config: &StoreConfig,
    options: &SqliteOptions,
) -> impl FnOnce(&mut db::Connection) -> Result<(), StoreError> + use<> {
    let busy = config.busy_timeout;
    let maximum = config.limits.max_document_bytes;
    let capacity = options.statement_cache_capacity;
    let ancestry = options.max_mcp_ancestry;
    move |db| {
        db.configure_sqlite(busy, maximum, capacity, ancestry)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        Ok(())
    }
}

fn schema(db: &mut rusqlite::Connection) -> Result<(), StoreError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let application: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == 0 && application == 0 {
        initialize_empty(&tx, Layout::Separate)?;
    } else if application != APPLICATION_ID || version != SCHEMA_VERSION {
        return Err(StoreError::Schema);
    }
    tx.commit()?;
    Ok(())
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Layout {
    #[default]
    Separate,
    Shared,
    Ranges,
}

const LOCATION: &str = include_str!("inspection/location.sql");

impl Layout {
    fn payload(self) -> String {
        if self == Self::Ranges {
            format!(", {LOCATION}")
        } else {
            "REFERENCES checkpoint_payloads(payload_digest)".into()
        }
    }

    fn install(self, tx: &rusqlite::Transaction<'_>) -> Result<&'static str, StoreError> {
        Ok(match self {
            Self::Separate => {
                tx.execute_batch(SCHEMA)?;
                tx.execute_batch(include_str!("inspection/catalog.sql"))?;
                "inspection_record_keys"
            },
            Self::Ranges => {
                let tables = format!(include_str!("inspection/ranges.sql"), location = LOCATION);
                tx.execute_batch(&tables)?;
                tx.execute_batch(include_str!("inspection/ordinals.sql"))?;
                tx.execute_batch(include_str!("../store.sql"))?;
                "record_heads"
            },
            Self::Shared => {
                tx.execute_batch(SPLIT_SCHEMA)?;
                "record_heads"
            },
        })
    }
}

pub(super) fn initialize_empty(
    tx: &rusqlite::Transaction<'_>,
    layout: Layout,
) -> Result<(), StoreError> {
    let tables: i64 = tx.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
        [],
        |r| r.get(0),
    )?;
    if tables != 0 {
        return Err(StoreError::Schema);
    }
    let catalog = layout.install(tx)?;
    let inspection = format!(
        include_str!("inspection/schema.sql"),
        record_catalog = catalog,
        payload = layout.payload()
    );
    for schema in [
        REGISTRATION_SCHEMA,
        ARTIFACT_SCHEMA,
        RUN_SCHEMA,
        LATE_SCHEMA,
        MCP_SCHEMA,
        MCP_URL_SCHEMA,
        MCP_SUBSCRIPTIONS_SCHEMA,
        MCP_TASKS_SCHEMA,
        MCP_REMOTE_TASKS_SCHEMA,
        &inspection,
    ] {
        tx.execute_batch(schema)?;
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

pub(super) fn wal(db: &rusqlite::Connection) -> Result<(), StoreError> {
    db.pragma_update(None, "journal_mode", "WAL")?;
    let mode: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    if mode != "wal" {
        return Err(StoreError::Schema);
    }
    Ok(())
}
