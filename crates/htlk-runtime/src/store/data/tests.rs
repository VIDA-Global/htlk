use super::*;
mod coordination;
mod owner;

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_management_reopens_without_accepting_execution_clients() {
    let mut settings = PostgresConfig::new(std::env::var("HTLK_TEST_POSTGRES_URL").unwrap());
    settings.schema = format!("htlk_data_{}", std::process::id());
    let data = DataStore::initialize_postgres(settings.clone(), Default::default())
        .await
        .unwrap();
    let reader = DataStore::open_postgres(settings.clone(), Default::default())
        .await
        .unwrap();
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
