use super::*;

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
    registration(&data, &reader).await;
    data.close().await.unwrap();
    reader.close().await.unwrap();
}

async fn registration(data: &DataStore, reader: &DataStore) {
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
}

#[tokio::test]
async fn dedicated_layout_is_not_execution_and_registration_rolls_back() {
    let path = std::env::temp_dir().join(format!("htlk-data-{}.sqlite", std::process::id()));
    let data = DataStore::open_sqlite(&path, Default::default())
        .await
        .unwrap();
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
    registration(&data, &reader).await;
    data.close().await.unwrap();
    reader.close().await.unwrap();
    std::fs::remove_file(path).unwrap();
}
