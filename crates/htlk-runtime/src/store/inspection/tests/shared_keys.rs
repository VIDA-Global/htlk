use super::*;

// Exercise the existing low-level storage contracts with the split catalog.
// Production split runs still start through runtime admission.
async fn fixture() -> Store {
    layout_fixture(schema::Layout::Shared).await
}

pub(super) async fn layout_fixture(layout: schema::Layout) -> Store {
    let options = StoreOptions::default();
    let worker = Connection::open_in_memory(options.queue_capacity)
        .await
        .unwrap();
    worker
        .call(move |db| {
            db.pragma_update(None, "foreign_keys", true)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            schema::initialize_empty(&tx, layout)?;
            tx.commit()?;
            db.use_layout(layout)?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    Store::from_connection(worker, StoreConfig::default(), options)
}

#[actix::test]
async fn shared_keys_preserve_pinned_pages_revisions_and_expiry() {
    frozen_contract(&fixture().await).await;
    initialization_and_expiry(&fixture().await).await;
}

#[actix::test]
async fn shared_keys_preserve_batch_rollback_receipts_and_stable_ordinals() {
    let store = fixture().await;
    batch_abort_contract(&store).await;
    store.connection.call(|db| {
        let read = || db.query_row(
            "SELECT record_number,created_position FROM inspection_record_keys WHERE record_id='candidate'",
            [], |r| Ok((r.get::<_, i64>(0)?,r.get::<_, i64>(1)?)),
        );
        let original = read()?;
        assert!(db.execute("UPDATE record_heads SET record_id='changed' WHERE record_id='candidate'",[]).is_err());
        db.execute_batch("VACUUM")?;
        assert_eq!(read()?,original);
        assert_eq!(original.0,1);
        Ok::<_, StoreError>(())
    }).await.unwrap();
}

#[actix::test]
async fn split_owner_reopens_separate_keys_and_rejects_a_mislabeled_catalog() {
    let path = std::env::temp_dir().join(format!("htlk-old-keys-{}.sqlite", std::process::id()));
    let store = Store::open(&path, Default::default()).await.unwrap();
    batch_abort_contract(&store).await;
    let position = store.inspection_position().await.unwrap();
    store.close().await.unwrap();
    {
        let db = ::rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("DROP TABLE graph_provenance;
          CREATE TABLE execution_binding(singleton INTEGER PRIMARY KEY CHECK(singleton=1),management TEXT NOT NULL) STRICT;
          INSERT INTO execution_binding VALUES(1,lower(hex(randomblob(16))));
          PRAGMA application_id=0x48544c52;").unwrap();
    }
    let old = ExecutionStore::open(&path, Default::default())
        .await
        .unwrap();
    assert_eq!(old.inspection_position().await.unwrap(), position);
    let snapshot = old
        .open_inspection_snapshot(&seed("batch-abort").run_id, Some(&position))
        .await
        .unwrap();
    let candidate = old
        .inspection_record(&snapshot, &write("candidate", None, 0).key)
        .await
        .unwrap();
    assert_eq!(candidate.payload, Value::Integer(2));
    old.close().await.unwrap();
    ::rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 21)
        .unwrap();
    assert!(matches!(
        ExecutionStore::open(&path, Default::default()).await,
        Err(StoreError::Schema)
    ));
    std::fs::remove_file(path).unwrap();
}
