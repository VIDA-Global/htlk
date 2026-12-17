use super::*;

#[actix::test]
async fn stored_bytes_distinguish_missing_content_over_budget_and_inspection_truncation() {
    let (store, mut artifact, _) = setup().await;
    let id = artifact.metadata().artifact_id();
    let digest = artifact.metadata().storage_reference();
    let size = artifact.bytes().len();
    assert_eq!(
        store.artifact_bytes(id, digest).await,
        Err(StoreError::Corrupt)
    );
    let mut bounded = store.clone();
    bounded.config.limits.max_document_bytes = size - 1;
    assert_eq!(
        bounded.stage_artifact(&artifact).await,
        Err(StoreError::Invalid)
    );
    assert_eq!(
        prepare_blobs(std::slice::from_mut(&mut artifact), &bounded.config.limits),
        Err(StoreError::Invalid)
    );
    assert_eq!(
        store.artifact_bytes_limited(id, digest, size).await,
        Err(StoreError::Missing)
    );
    store.stage_artifact(&artifact).await.unwrap();
    assert_eq!(
        bounded.artifact_bytes(id, digest).await,
        Err(StoreError::Invalid)
    );
    bounded.config.limits.max_document_bytes = size;
    assert_eq!(
        bounded
            .artifact_bytes_limited(id, digest, size - 1)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        bounded.artifact_bytes(id, digest).await.unwrap(),
        artifact.bytes()
    );
    store
        .connection
        .call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction()?;
            let limits = Limits {
                max_document_bytes: size - 1,
                ..Default::default()
            };
            assert_eq!(read_blob(&tx, digest, &limits), Err(StoreError::Invalid));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(store.artifact_metadata(id).await, Err(StoreError::Missing));
}

#[actix::test]
async fn recovery_and_point_reads_require_final_metadata_under_its_exact_identity() {
    let (store, artifact, lease) = setup().await;
    store.stage_artifact(&artifact).await.unwrap();
    store
        .commit(&lease, transition("accept", vec![write(&artifact)]))
        .await
        .unwrap();
    let before = store.run_header(lease.run_id()).await.unwrap();
    // Simulate a lost derived index; only valid canonical heads may rebuild it.
    store
        .connection
        .call(|db| db.execute("DELETE FROM artifact_producers", []))
        .await
        .unwrap();
    let id = artifact.metadata().artifact_id();
    let other = Digest::from_bytes([7; 32])
        .to_string()
        .parse::<ArtifactId>()
        .unwrap();
    for (key, final_record) in [(id, false), (other, true), (id, true)] {
        store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE record_heads SET record_id=?1,final=?2 WHERE family='artifact'",
                    params![key.to_string(), final_record],
                )
            })
            .await
            .unwrap();
        let read = store.artifact_metadata(key).await;
        let recovered = store.recover_artifacts(&lease, vec![], 1).await;
        if key == id && final_record {
            assert_eq!(&read.unwrap(), artifact.metadata());
            recovered.unwrap();
        } else {
            assert_eq!(read, Err(StoreError::Corrupt));
            assert_eq!(recovered, Err(StoreError::Corrupt));
        }
        assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
        let slots = store
            .connection
            .call(|db| {
                db.query_row("SELECT count(*) FROM artifact_producers", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(slots, i64::from(key == id && final_record));
    }
}
