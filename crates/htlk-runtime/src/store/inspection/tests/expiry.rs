use super::*;
mod publication;
use crate::VerifiedExecutable;
use crate::{
    artifact::{ArtifactInput, ArtifactProducer, PreparedArtifact},
    records::{InputManifest, SecurityLabels},
    run::PreparedRun,
};
use htlk_executable::{BuiltinType, PortTable, ValueType};

pub(super) async fn initialization_and_expiry(
    store: &Store,
) -> (PreparedArtifact, InspectionSnapshot) {
    let (run, admitted) = initialize(store).await;
    let artifact = publish(store, &run, &admitted).await;
    let retained = store.open_inspection_snapshot(&run, None).await.unwrap();
    let expired = expire(store, &run, &artifact, &retained).await;
    check_lazy_reads(store, &artifact, &retained, &expired).await;
    check_tombstone(store, &artifact, &expired).await;
    (artifact, expired)
}

pub(super) async fn sqlite_projection_damage(
    store: &Store,
    artifact: &PreparedArtifact,
    expired: &InspectionSnapshot,
) {
    let id = artifact.metadata().artifact_id();
    for family in ["artifact", "tombstone"] {
        for change in ["final=0", "revision=0"] {
            let sql = format!(
                "UPDATE inspection_changes SET {change} WHERE record_number IN (SELECT record_number FROM inspection_record_keys WHERE family='{family}')"
            );
            integrity::inject(store, &sql).await;
            assert!(matches!(
                store.inspection_artifact(expired, id).await,
                Err(StoreError::Corrupt)
            ));
            integrity::restore(store).await;
        }
    }
}

async fn check_tombstone(store: &Store, artifact: &PreparedArtifact, expired: &InspectionSnapshot) {
    let id = artifact.metadata().artifact_id();
    let key = RecordKey {
        family: RecordFamily::Tombstone,
        id: id.to_string(),
    };
    let original = store.inspection_record(expired, &key).await.unwrap();
    let Value::Map(fields) = &original.payload else {
        panic!()
    };
    for (key, value) in [
        ("expired_at_ms", Value::Null),
        ("expired_at_ms", Value::Integer(-1)),
        ("reason", Value::Text("unverified".into())),
        ("artifact_id", Value::Text("other".into())),
    ] {
        let entries = fields.iter().map(|(k, v)| {
            (
                k.into(),
                if k == key {
                    value.clone()
                } else {
                    v.clone()
                },
            )
        });
        let payload = Value::Map(cbor::Map::try_from_entries(entries).unwrap());
        let changed = StoredRecord {
            payload,
            ..original.clone()
        };
        assert_eq!(expiry(changed, id), Err(StoreError::Corrupt));
    }
    let malformed = StoredRecord {
        payload: Value::Null,
        ..original.clone()
    };
    assert_eq!(expiry(malformed, id), Err(StoreError::Corrupt));
    assert_eq!(expiry(original, id), Ok(20));
}

async fn initialize(store: &Store) -> (RunId, VerifiedExecutable<'static>) {
    let (admitted, bytes) = registration::tests::executable();
    store
        .store_graph(&admitted, &bytes, &Value::Null)
        .await
        .unwrap();
    let before = store.inspection_position().await.unwrap();
    let run = store.reserve_run_id().await.unwrap();
    let (prepared, request) = prepare(&admitted, run.clone());
    store
        .initialize_run(prepared, request, runs::AdmissionTime::Relative(0), 100)
        .await
        .unwrap();
    check_initial(store, &run, before).await;
    (run, admitted)
}

fn prepare(admitted: &VerifiedExecutable<'_>, run: RunId) -> (PreparedRun, runs::HostRequest) {
    let limits = Limits::default();
    let prepared = PreparedRun {
        audit_retention_ms: 10,
        run_id: run.clone(),
        fingerprint: admitted.fingerprint(),
        definition: admitted.document().fields().root_scope,
        principal: "host".into(),
        inputs: InputManifest::freeze(
            &PortTable::default(),
            vec![],
            SecurityLabels::default(),
            &limits,
        )
        .unwrap(),
        artifacts: vec![],
        failure: None,
        run_limits: admitted.policy().fields().defaults.clone(),
        scope_limits: admitted.policy().fields().defaults.clone(),
        requested_limits: Default::default(),
        limits: limits.clone(),
    };
    let request = runs::HostRequest {
        principal: "host".into(),
        method: "start_run".into(),
        target: admitted.fingerprint().to_string(),
        key: "start".into(),
        digest: Digest::from_bytes([3; 32]),
    };
    (prepared, request)
}

async fn check_initial(store: &Store, run: &RunId, before: StorePosition) {
    let initialized = store.open_inspection_snapshot(run, None).await.unwrap();
    assert_eq!(initialized.position().number(), before.number() + 1);
    assert_eq!(initialized.header().sequence, 2);
    assert_eq!(
        store.open_inspection_snapshot(run, Some(&before)).await,
        Err(StoreError::Missing)
    );
    assert!(
        !store
            .inspection_record_page(&initialized, RecordFamily::Scope, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let changes = store
        .inspection_changes(0, Some(initialized.position()), 100)
        .await
        .unwrap();
    assert!(
        changes
            .iter()
            .all(|c| c.position == *initialized.position() && c.sequence == 2)
    );
}

async fn publish(
    store: &Store,
    run: &RunId,
    admitted: &VerifiedExecutable<'_>,
) -> PreparedArtifact {
    let limits = Limits::default();
    let lease = store.acquire(run, "owner".into(), 0, 100).await.unwrap();
    let artifact = PreparedArtifact::new(
        admitted,
        ArtifactInput {
            producer: ArtifactProducer::RunInput {
                run_id: run.clone(),
                extension_number: 0,
                port: "seed".parse().unwrap(),
            },
            value_type: &ValueType::builtin(BuiltinType::String),
            value: &Value::Text("retained".into()),
            input_artifact_ids: vec![],
            security_labels: SecurityLabels::default(),
            accepted_at: 1,
        },
        &limits,
    )
    .unwrap();
    let staged = store.inspection_position().await.unwrap();
    store.stage_artifact(&artifact).await.unwrap();
    assert_eq!(
        store.inspection_position().await.unwrap(),
        staged,
        "staging is not publication"
    );
    let mut publication = transition(
        "publish",
        vec![RecordWrite {
            key: RecordKey {
                family: RecordFamily::Artifact,
                id: artifact.metadata().artifact_id().to_string(),
            },
            expected_revision: None,
            final_record: true,
            payload: artifact.metadata().to_value(&limits).unwrap(),
        }],
        1,
    );
    publication.next_status = Some(RunStatus::Succeeded);
    store.commit(&lease, publication).await.unwrap();
    artifact
}

async fn expire(
    store: &Store,
    run: &RunId,
    artifact: &PreparedArtifact,
    retained: &InspectionSnapshot,
) -> InspectionSnapshot {
    let id = artifact.metadata().artifact_id();
    assert_eq!(
        store
            .inspection_artifact(retained, id)
            .await
            .unwrap()
            .expired_at_ms,
        None
    );
    assert_eq!(
        store
            .expire_artifact(artifact.metadata(), "host", 20, 10)
            .await
            .unwrap(),
        crate::retention::RetentionDisposition::Expired { at_ms: 20 }
    );
    let expired = store.open_inspection_snapshot(run, None).await.unwrap();
    assert_eq!(
        store
            .inspection_artifact(&expired, id)
            .await
            .unwrap()
            .expired_at_ms,
        Some(20)
    );
    assert_eq!(
        store
            .inspection_artifact(retained, id)
            .await
            .unwrap()
            .expired_at_ms,
        None
    );
    assert_eq!(
        store
            .artifact_bytes(id, artifact.metadata().storage_reference())
            .await,
        Err(StoreError::Expired)
    );
    expired
}

async fn check_lazy_reads(
    store: &Store,
    artifact: &PreparedArtifact,
    retained: &InspectionSnapshot,
    expired: &InspectionSnapshot,
) {
    let id = artifact.metadata().artifact_id();
    store.collect_garbage(None, 100).await.unwrap();
    // Removing the byte table makes accidental eager value reads fail loudly.
    store
        .connection
        .call(|db| db.execute_batch("DROP TABLE value_blobs"))
        .await
        .unwrap();
    assert_eq!(
        store
            .inspection_artifact(retained, id)
            .await
            .unwrap()
            .metadata,
        *artifact.metadata()
    );
    assert_eq!(
        store
            .inspection_artifact(expired, id)
            .await
            .unwrap()
            .expired_at_ms,
        Some(20)
    );
    assert_eq!(
        store
            .inspection_journal(retained, 0, 100)
            .await
            .unwrap()
            .last()
            .unwrap()
            .sequence,
        retained.header().sequence
    );
}
