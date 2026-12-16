use super::*;

async fn reader(path: &TempDb, bytes: usize) -> SqliteStore {
    let mut config = StoreConfig {
        max_page_size: 512,
        ..Default::default()
    };
    config.limits.max_document_bytes = bytes;
    SqliteStore::open(path.path(), config).await.unwrap()
}

#[actix::test]
async fn outbox_pages_use_exact_encoded_bounds_including_array_header_growth() {
    let path = TempDb::new();
    let store = reader(&path, Limits::default().max_document_bytes).await;
    let seed = seed("delivery");
    store.create_run(seed.clone()).await.unwrap();
    let lease = store
        .acquire(&seed.run_id, "owner".into(), 1, 1000)
        .await
        .unwrap();
    for n in 0..256 {
        let id = format!("event-{n}");
        store
            .commit(
                &lease,
                transition(&id, vec![write(&id, None, false, n)], 2 + n),
            )
            .await
            .unwrap();
    }
    let notices = store.pending_outbox(512).await.unwrap();
    assert!(notices.len() >= 256);
    for n in [1, 24, 256] {
        let encoded = Value::Array(
            notices[..n]
                .iter()
                .map(|notice| {
                    Value::Array(vec![
                        Value::Text(notice.run_id.to_string()),
                        Value::Integer(notice.sequence),
                    ])
                })
                .collect(),
        );
        let size = cbor::encode(&encoded, &Limits::default()).unwrap().len();
        let exact = reader(&path, size).await;
        assert_eq!(exact.pending_outbox(512).await.unwrap(), notices[..n]);
        exact.close().await.unwrap();
        let short = reader(&path, size - 1).await;
        if n == 1 {
            assert_eq!(short.pending_outbox(512).await, Err(StoreError::Invalid));
        } else {
            assert_eq!(short.pending_outbox(512).await.unwrap(), notices[..n - 1]);
        }
        short.close().await.unwrap();
    }
    assert_eq!(store.pending_outbox(512).await.unwrap(), notices);
}

#[actix::test]
async fn invalid_delivery_ranges_and_suppressed_updates_cannot_clear_pending_notices() {
    let path = TempDb::new();
    let store = SqliteStore::open(path.path(), StoreConfig::default())
        .await
        .unwrap();
    store.create_run(seed("pending")).await.unwrap();
    let notices = store.pending_outbox(10).await.unwrap();
    let mut missing = notices[0].clone();
    missing.sequence = 0;
    assert_eq!(store.acknowledge(&missing).await, Err(StoreError::Missing));
    let db = ::rusqlite::Connection::open(path.path()).unwrap();
    db.pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    for (span, pending) in [(0, 1), (9, 1), (2, 1), (1, -1), (1, 2)] {
        db.execute("UPDATE outbox SET span=?1,pending=?2", [span, pending])
            .unwrap();
        assert_eq!(store.pending_outbox(10).await, Err(StoreError::Corrupt));
        assert_eq!(
            store.acknowledge(&notices[0]).await,
            Err(StoreError::Corrupt)
        );
    }
    db.execute_batch(
        "UPDATE outbox SET span=1,pending=1;
        CREATE TRIGGER suppressed BEFORE UPDATE ON outbox BEGIN SELECT RAISE(IGNORE); END;",
    )
    .unwrap();
    assert_eq!(
        store.acknowledge(&notices[0]).await,
        Err(StoreError::Corrupt)
    );
    assert_eq!(store.pending_outbox(10).await.unwrap(), notices);
    db.execute_batch("DROP TRIGGER suppressed").unwrap();
    store.acknowledge(&notices[0]).await.unwrap();
    store.acknowledge(&notices[0]).await.unwrap();
    assert!(store.pending_outbox(10).await.unwrap().is_empty());
}

#[actix::test]
async fn incompatible_or_unrepresentable_journal_entries_are_not_end_of_history() {
    let path = TempDb::new();
    let store = reader(&path, 512).await;
    let run = seed("history");
    store.create_run(run.clone()).await.unwrap();
    let db = ::rusqlite::Connection::open(path.path()).unwrap();
    db.pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    for (change, error) in [
        ("record_version='unsupported'", StoreError::Corrupt),
        ("record_version='0.1',timestamp_ms=-1", StoreError::Corrupt),
        ("timestamp_ms=0,payload=zeroblob(513)", StoreError::Invalid),
        ("payload=zeroblob(512)", StoreError::Invalid),
    ] {
        db.execute(&format!("UPDATE journal SET {change}"), [])
            .unwrap();
        assert_eq!(store.journal(&run.run_id, 0, 1).await, Err(error));
    }
}
