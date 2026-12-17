use super::*;
use crate::retention::RetentionDisposition;

async fn published() -> (SqliteStore, PreparedArtifact, RunLease) {
    let (store, artifact, lease) = setup().await;
    store.stage_artifact(&artifact).await.unwrap();
    store
        .commit(&lease, transition("publish", vec![write(&artifact)]))
        .await
        .unwrap();
    (store, artifact, lease)
}

async fn finish(store: &SqliteStore, lease: &RunLease) {
    let mut end = transition("finish", vec![]);
    end.next_status = Some(RunStatus::Succeeded);
    store.commit(lease, end).await.unwrap();
}

#[actix::test]
async fn collection_pages_count_protected_blobs_and_preserve_uncommitted_staging_until_terminal() {
    let (store, artifact, lease) = published().await;
    let orphan = htlk_executable::digest::hash_bytes(&[0xf6]);
    store
        .connection
        .call(move |db| {
            db.execute(
                "INSERT INTO value_blobs(blob_digest,value_bytes) VALUES(?1,x'f6')",
                [orphan.to_string()],
            )
        })
        .await
        .unwrap();
    for size in [0, store.config.max_page_size + 1] {
        assert!(matches!(
            store.collect_garbage(None, size).await,
            Err(StoreError::Invalid)
        ));
    }
    let mut keys = [orphan, artifact.metadata().storage_reference()];
    keys.sort();
    let mut cursor = None;
    for digest in keys {
        let page = store.collect_garbage(cursor, 1).await.unwrap();
        assert_eq!(
            (page.scanned, page.removed, page.next),
            (1, 0, Some(digest))
        );
        cursor = page.next;
    }
    let end = store.collect_garbage(cursor, 1).await.unwrap();
    assert_eq!((end.scanned, end.removed, end.next), (0, 0, None));
    let expire = || store.expire_artifact(artifact.metadata(), "owner", 5, 0);
    assert_eq!(expire().await.unwrap(), RetentionDisposition::Protected);
    finish(&store, &lease).await;
    let page = store.collect_garbage(None, 3).await.unwrap();
    assert_eq!((page.scanned, page.removed, page.next), (2, 1, None));
    assert_eq!(
        expire().await.unwrap(),
        RetentionDisposition::Expired { at_ms: 5 }
    );
    let last = store.collect_garbage(None, 1).await.unwrap();
    assert_eq!(last.next, Some(artifact.metadata().storage_reference()));
    assert_eq!(last.removed, 1);
    assert_eq!(store.collect_garbage(None, 1).await.unwrap().scanned, 0);
}

#[actix::test]
async fn damaged_expiry_evidence_cannot_authorize_deleting_a_blob() {
    let (store, artifact, lease) = published().await;
    finish(&store, &lease).await;
    let expire = || store.expire_artifact(artifact.metadata(), "owner", 5, 0);
    assert_eq!(
        expire().await.unwrap(),
        RetentionDisposition::Expired { at_ms: 5 }
    );
    let id = artifact.metadata().artifact_id().to_string();
    let payload = |id: String, reason: &str, time| {
        Value::Map(
            Map::try_from_entries([
                ("artifact_id".into(), Value::Text(id)),
                ("reason".into(), Value::Text(reason.into())),
                ("expired_at_ms".into(), time),
            ])
            .unwrap(),
        )
    };
    let reason = "retention_expired";
    let time = Value::Integer(5);
    for (sealed, value) in [
        (false, payload(id.clone(), reason, time.clone())),
        (true, Value::Null),
        (true, payload("other".into(), reason, time.clone())),
        (true, payload(id.clone(), "cancelled", time)),
        (true, payload(id, reason, Value::Null)),
    ] {
        let bytes = cbor::encode(&value, &Limits::default()).unwrap();
        store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE record_heads SET final=?1 WHERE family='tombstone'",
                    [sealed],
                )?;
                db.execute(
                    "UPDATE checkpoint_payloads SET payload=?1 WHERE payload_digest IN
                    (SELECT payload_digest FROM record_heads WHERE family='tombstone')",
                    [bytes],
                )
            })
            .await
            .unwrap();
        assert_eq!(expire().await, Err(StoreError::Corrupt));
        assert!(matches!(
            store.collect_garbage(None, 2).await,
            Err(StoreError::Corrupt)
        ));
    }
    let count = store
        .connection
        .call(|db| {
            db.query_row("SELECT count(*) FROM value_blobs", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
}
