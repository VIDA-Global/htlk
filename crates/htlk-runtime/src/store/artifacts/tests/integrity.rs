use super::*;
use crate::artifact::ArtifactError;
use crate::records::{InputValue, RuntimeRecordError};

#[actix::test]
async fn proposed_run_inputs_have_no_parents_and_require_nonnegative_acceptance_time() {
    let (_, artifact, _) = setup().await;
    let (executable, _) = registration::tests::executable();
    let limits = &Limits::default();
    let original = artifact.metadata();
    let prepare = |accepted_at, input_artifact_ids| {
        PreparedArtifact::new(
            &executable,
            ArtifactInput {
                producer: original.producer().clone(),
                value_type: original.value_type(),
                value: &Value::Text("protected".into()),
                security_labels: original.security_labels().clone(),
                accepted_at,
                input_artifact_ids,
            },
            limits,
        )
    };
    assert!(matches!(prepare(-1, vec![]), Err(ArtifactError::Shape)));
    assert!(matches!(
        prepare(0, vec![original.artifact_id()]),
        Err(ArtifactError::Shape)
    ));
    assert!(matches!(
        artifact.metadata_at(-1),
        Err(ArtifactError::Shape)
    ));
    assert_eq!(
        prepare(0, vec![]).unwrap().metadata(),
        &artifact.metadata_at(0).unwrap()
    );
    assert!(matches!(
        ArtifactMetadata::from_value(&Value::Null, limits),
        Err(ArtifactError::Shape)
    ));
    let bytes = artifact.bytes();
    let mut bounded = limits.clone();
    bounded.max_document_bytes = bytes.len() - 1;
    assert!(matches!(
        original.verify_value(bytes, &bounded),
        Err(ArtifactError::Limit)
    ));
    bounded.max_document_bytes += 1;
    // The blob fits, but the typed digest also includes its type envelope.
    assert!(matches!(
        original.verify_value(bytes, &bounded),
        Err(ArtifactError::Identity(_))
    ));
    assert_eq!(
        original.verify_value(bytes, limits).unwrap(),
        Value::Text("protected".into())
    );
}

#[test]
fn an_inline_artifact_shaped_object_never_becomes_a_handle_or_a_protection_grant() {
    let limits = &Limits::default();
    let id = Digest::from_bytes([7; 32]).to_string().parse().unwrap();
    let handle = InputValue::Artifact(id);
    let raw = handle.to_value(limits).unwrap();
    let inline = InputValue::Inline(raw.clone());
    assert_eq!(InputValue::from_value(&raw, limits).unwrap(), handle);
    assert_eq!(
        InputValue::from_value(&inline.to_value(limits).unwrap(), limits).unwrap(),
        inline
    );
    for json in [
        "null",
        r#"{"kind":"artifact","artifact_id":null}"#,
        r#"{"kind":"artifact","artifact_id":"bad"}"#,
        r#"{"kind":"inline","artifact_id":"x"}"#,
        r#"{"kind":"unknown","value":null}"#,
        r#"{"kind":"inline","value":null,"security_labels":[]}"#,
    ] {
        let doc = htlk_executable::JsonDocument::new(json.as_bytes(), limits).unwrap();
        assert!(matches!(
            InputValue::from_value(doc.value(), limits),
            Err(RuntimeRecordError::Input)
        ));
    }
    assert!(matches!(
        SecurityLabels::from_value(&Value::Array(vec![raw]), limits),
        Err(RuntimeRecordError::Manifest)
    ));
}

#[actix::test]
async fn stored_bytes_distinguish_missing_content_over_budget_and_inspection_truncation() {
    let (store, artifact, _) = setup().await;
    check_blob_limits(store, artifact).await;
}

#[cfg(feature = "postgres")]
#[actix::test]
async fn postgres_projection_distinguishes_truncation_from_invalid_or_corrupt_bytes() {
    let (store, artifact, _) = publication::postgres_input("blob_limits").await;
    check_blob_limits(store, artifact).await;
}

async fn check_blob_limits(store: Store, mut artifact: PreparedArtifact) {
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
    store
        .connection
        .call(move |db| db.execute("UPDATE value_blobs SET value_bytes=?1", [vec![0_u8; size]]))
        .await
        .unwrap();
    assert_eq!(
        store.artifact_bytes(id, digest).await,
        Err(StoreError::Corrupt)
    );
}

#[actix::test]
async fn recovery_keeps_valid_slots_and_checks_manifest_before_materializing_values() {
    let (store, artifact, lease) = setup().await;
    store.stage_artifact(&artifact).await.unwrap();
    store
        .commit(&lease, transition("accept", vec![write(&artifact)]))
        .await
        .unwrap();
    let id = artifact.metadata().artifact_id();
    let digest = artifact.metadata().content_digest();
    let labels = artifact.metadata().security_labels().clone();
    let (metadata, bytes) = store
        .recovery_artifact(id, Some((digest, labels.clone())))
        .await
        .unwrap();
    assert_eq!(&metadata, artifact.metadata());
    assert_eq!(bytes, artifact.bytes());

    store.connection.call(|db| db.execute_batch(
        "CREATE TRIGGER no_slot_churn BEFORE DELETE ON artifact_producers BEGIN SELECT RAISE(ABORT, 'replaced valid slot'); END;"
    )).await.unwrap();
    store
        .recover_artifacts(&lease, vec![id], 1, None, Default::default())
        .await
        .unwrap();

    // Make content unavailable in this isolated memory database. A label
    // mismatch must still be reported before any content lookup is attempted.
    store
        .connection
        .call(|db| db.execute_batch("ALTER TABLE value_blobs RENAME TO offline_blobs"))
        .await
        .unwrap();
    assert!(matches!(
        store
            .recovery_artifact(id, Some((digest, SecurityLabels::default())))
            .await,
        Err(StoreError::Corrupt)
    ));
    assert!(matches!(
        store.recovery_artifact(id, Some((digest, labels))).await,
        Err(StoreError::Database)
    ));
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
    assert_eq!(
        store.verify_artifacts(&lease, vec![], 1).await,
        Err(StoreError::Corrupt)
    );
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
        let recovered = store
            .recover_artifacts(&lease, vec![], 1, None, Default::default())
            .await;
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

#[actix::test]
async fn warm_recovery_drops_proofs_after_capacity_or_codec_reduction() {
    let (store, artifact, lease) = setup().await;
    store.stage_artifact(&artifact).await.unwrap();
    store
        .commit(&lease, transition("accept", vec![write(&artifact)]))
        .await
        .unwrap();
    let warm = async || {
        let mut checks = RecoveryChecks::default();
        checks.capacity = 1;
        let checks = store
            .recover_artifacts(&lease, vec![], 1, None, checks)
            .await
            .unwrap();
        assert_eq!(checks.verified_count(), 1);
        checks
    };
    let mut disabled = warm().await;
    disabled.capacity = 0;
    let cold = store
        .recover_artifacts(&lease, vec![], 1, None, disabled)
        .await
        .unwrap();
    assert_eq!(cold.verified_count(), 0);
    let mut strict = store.clone();
    strict.config.limits.max_depth = 1;
    let expected = strict
        .verify_artifacts(&lease, vec![], 1)
        .await
        .unwrap_err();
    assert_eq!(
        strict
            .recover_artifacts(&lease, vec![], 1, None, warm().await)
            .await,
        Err(expected)
    );
}

#[actix::test]
async fn warm_recovery_rehashes_blobs_and_rechecks_the_producer_index() {
    let (store, artifact, lease) = setup().await;
    store.stage_artifact(&artifact).await.unwrap();
    store
        .commit(&lease, transition("accept", vec![write(&artifact)]))
        .await
        .unwrap();
    let mut checks = RecoveryChecks::default();
    checks.capacity = 1;
    let checks = store
        .recover_artifacts(&lease, vec![], 1, None, checks)
        .await
        .unwrap();
    assert_eq!(checks.verified_count(), 1);
    store
        .connection
        .call(|db| db.execute_batch("DELETE FROM artifact_producers"))
        .await
        .unwrap();
    let checks = store
        .recover_artifacts(&lease, vec![], 1, None, checks)
        .await
        .unwrap();
    store.verify_artifacts(&lease, vec![], 1).await.unwrap();
    store
        .connection
        .call(|db| {
            db.execute_batch("UPDATE value_blobs SET value_bytes=zeroblob(length(value_bytes))")
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .recover_artifacts(&lease, vec![], 1, None, checks)
            .await,
        Err(StoreError::Corrupt)
    );
}
