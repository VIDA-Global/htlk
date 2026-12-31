use super::*;
mod coordination;
mod owner;

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_management_reopens_without_accepting_execution_clients() {
    let mut settings = PostgresConfig::new(std::env::var("HTLK_TEST_POSTGRES_URL").unwrap())
        .with_max_mcp_ancestry(7);
    settings.schema = format!("htlk_data_{}", std::process::id());
    let config = StoreConfig {
        busy_timeout: Duration::from_secs(65),
        ..Default::default()
    };
    let options = StoreOptions {
        max_busy_timeout: config.busy_timeout,
        queue_capacity: 3,
        ..Default::default()
    };
    let data = DataStore::initialize_postgres_with_options(
        settings.clone(),
        config.clone(),
        options.clone(),
    )
    .await
    .unwrap();
    let reader = DataStore::open_postgres_with_options(settings.clone(), config, options)
        .await
        .unwrap();
    assert_eq!(reader.options().queue_capacity, 3);
    let ancestry = reader
        .registry
        .connection
        .call(|db| Ok::<_, StoreError>(db.max_mcp_ancestry()))
        .await
        .unwrap();
    assert_eq!(ancestry, 7);
    assert_eq!(data.namespace(), reader.namespace());
    assert!(matches!(
        PostgresStore::initialize(settings, Default::default()).await,
        Err(StoreError::Schema)
    ));
    let graph = registration(&data, &reader).await;
    data.close().await.unwrap();
    reader.registry.graph_bytes(graph).await.unwrap();
    reader.close().await.unwrap();
}

async fn cached(store: &Store) -> bool {
    store
        .connection
        .call(|db| {
            #[cfg(not(feature = "postgres"))]
            let db::Connection::Sqlite(sqlite) = db;
            #[cfg(feature = "postgres")]
            let db::Connection::Sqlite(sqlite) = db else {
                unreachable!()
            };
            let query = "SELECT 987";
            sqlite
                .prepare_cached(query)
                .unwrap()
                .query_row([], |_| Ok(()))
                .unwrap();
            let count = sqlite
                .prepare_cached(query)
                .unwrap()
                .get_status(::rusqlite::StatementStatus::Run);
            Ok::<_, StoreError>(count > 0)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn split_connection_budgets_are_independent_and_checked_before_creation() {
    let path = std::env::temp_dir().join(format!("htlk-options-{}.sqlite", std::process::id()));
    let config = StoreConfig {
        max_page_size: 8000,
        busy_timeout: Duration::from_secs(61),
        ..Default::default()
    };
    let options = StoreOptions {
        max_busy_timeout: config.busy_timeout,
        queue_capacity: 7,
        ..Default::default()
    };
    let management = path.with_extension("data");
    let data = DataStore::open_sqlite_with_options(&management, config.clone(), options.clone())
        .await
        .unwrap();
    assert!(data.summaries(None, 8000).await.unwrap().is_empty());
    let small = StoreOptions {
        page_ceiling: 2,
        queue_capacity: 1,
        ..options.clone()
    };
    assert!(matches!(
        ExecutionStore::initialize_with_options(&path, config.clone(), &data, small.clone()).await,
        Err(StoreError::Invalid)
    ));
    assert!(!path.exists());
    let local = ExecutionStore::initialize_with_options(
        &path,
        StoreConfig {
            max_page_size: 2,
            ..config.clone()
        },
        &data,
        SqliteOptions {
            store: small,
            statement_cache_capacity: 0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(local.pending_outbox(3).await, Err(StoreError::Invalid));
    assert!(!cached(&local).await);
    assert_eq!(local.options().queue_capacity, 1);
    assert_eq!(data.options().queue_capacity, 7);
    let owner = local.owner().to_owned();
    local.close().await.unwrap();
    data.close().await.unwrap();
    let reopened = ExecutionStore::open_with_options(&path, config, options)
        .await
        .unwrap();
    assert_eq!(reopened.owner(), owner);
    assert!(cached(&reopened).await);
    assert!(reopened.pending_outbox(8000).await.unwrap().is_empty());
    reopened.close().await.unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(management).unwrap();
}

async fn registration(data: &DataStore, reader: &DataStore) -> Digest {
    let (graph, bytes) = registration::tests::executable();
    let id = graph.fingerprint();
    let evidence = Value::Text("separate evidence".into());
    data.registry
        .store_graph(&graph, &bytes, &evidence)
        .await
        .unwrap();
    data.registry
        .store_graph(&graph, &bytes, &evidence)
        .await
        .unwrap();
    assert_eq!(reader.registry.graph_bytes(id).await.unwrap(), bytes);
    let page = reader.registry.provenance(id, None, 4).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].1, evidence);
    id
}

#[tokio::test]
async fn dedicated_layout_is_not_execution_and_registration_rolls_back() {
    let path = std::env::temp_dir().join(format!("htlk-data-{}.sqlite", std::process::id()));
    let config = StoreConfig {
        max_page_size: 7,
        ..Default::default()
    };
    let data = DataStore::open_sqlite(&path, config).await.unwrap();
    assert_eq!(data.config().max_page_size, 7);
    assert!(matches!(
        Store::open(&path, Default::default()).await,
        Err(StoreError::Schema)
    ));
    let reader = DataStore::open_sqlite(&path, Default::default())
        .await
        .unwrap();
    assert_eq!(data.namespace(), reader.namespace());
    {
        let db = ::rusqlite::Connection::open(&path).unwrap();
        assert!(db.prepare("SELECT * FROM runs").is_err());
        db.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON graph_provenance BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        let (graph, bytes) = registration::tests::executable();
        assert_eq!(
            data.registry
                .store_graph(&graph, &bytes, &Value::Null)
                .await,
            Err(StoreError::Database)
        );
        assert_eq!(
            reader.registry.graph_bytes(graph.fingerprint()).await,
            Err(StoreError::Missing)
        );
        db.execute_batch("DROP TRIGGER fail").unwrap();
    }
    let graph = registration(&data, &reader).await;
    let clone = data.clone();
    data.close().await.unwrap();
    assert_eq!(
        clone.registry.graph_bytes(graph).await,
        Err(StoreError::Closed)
    );
    reader.registry.graph_bytes(graph).await.unwrap();
    reader.close().await.unwrap();
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn malformed_management_identity_is_never_replaced_on_reopen() {
    let path = std::env::temp_dir().join(format!("htlk-identity-{}.sqlite", std::process::id()));
    let data = DataStore::open_sqlite(&path, Default::default())
        .await
        .unwrap();
    let original = data.namespace().to_owned();
    data.close().await.unwrap();
    let db = ::rusqlite::Connection::open(&path).unwrap();
    let saved = || {
        db.query_row("SELECT namespace FROM data_identity", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap()
    };
    assert_eq!(saved(), original);
    assert_eq!(original.len(), 32);
    for invalid in ["a".repeat(31), "z".repeat(32)] {
        db.execute("UPDATE data_identity SET namespace=?1", [&invalid])
            .unwrap();
        assert!(matches!(
            DataStore::open_sqlite(&path, Default::default()).await,
            Err(StoreError::Corrupt)
        ));
        assert_eq!(saved(), invalid);
    }
    drop(db);
    std::fs::remove_file(path).unwrap();
}
