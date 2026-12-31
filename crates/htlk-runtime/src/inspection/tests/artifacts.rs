use super::*;

#[actix::test]
async fn wait_request_links_require_target_visibility_but_never_read_artifact_content() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let admitted = graph(&store, "wait.artifact").await;
    let run = run(&store, &admitted, "wait-run").await;
    let artifact = publish(&store, &admitted, &run).await;
    let id = artifact.metadata().artifact_id();
    let request = write(
        RecordFamily::Wait,
        "review",
        None,
        object([
            ("invocation_id", text(run.work)),
            ("state", text("open")),
            ("request_artifact_id", text(id)),
        ]),
    );
    store
        .commit(&run.lease, transition("open", vec![request]))
        .await
        .unwrap();
    let policy = Policy::all();
    policy.content.store(false, Ordering::SeqCst);
    let inspector = Inspector::new(store.clone(), policy.clone());
    let host = context("host", None);
    let snapshot = inspector
        .open_snapshot(&host, RunSelector::Id(run.id), None)
        .await
        .unwrap();
    let wait = reference(&snapshot, RecordFamily::Wait, "review");
    let target = reference(&snapshot, RecordFamily::Artifact, id);
    store
        .connection
        .call(|db| db.execute_batch("DROP TABLE value_blobs"))
        .await
        .unwrap();
    let follow = || {
        inspector.follow_relations(
            &host,
            &snapshot,
            &wait,
            RelationKind::WaitRequest,
            PageRequest::new(1),
        )
    };
    let links = follow().await.unwrap().items;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target.entity(), target.entity());
    assert_eq!(links[0].target.position_number(), wait.position_number());
    *policy.hidden.lock().unwrap() = Some(target.entity().clone());
    assert!(follow().await.unwrap().items.is_empty());
}

async fn store_with_tight_content_limit() -> Store {
    Store::in_memory_with_options(
        StoreConfig::default(),
        crate::store::StoreOptions {
            inspection_content_bytes: 1_048_576,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[test]
fn selected_artifact_bytes_are_separate_and_current_expiry_survives_an_old_pin() {
    actix::System::new().block_on(async {
        let store = store_with_tight_content_limit().await;
        let admitted = graph(&store, "artifact.test").await;
        let run = run(&store, &admitted, "artifact-run").await;
        let l = Limits::default();
        let artifact = PreparedArtifact::new(
            &admitted,
            ArtifactInput {
                producer: ArtifactProducer::RunInput {
                    run_id: run.id.clone(),
                    extension_number: 0,
                    port: "first".parse().unwrap(),
                },
                value_type: &ValueType::builtin(BuiltinType::String),
                value: &text("blob-secret"),
                input_artifact_ids: vec![],
                security_labels: labels(),
                accepted_at: 1,
            },
            &l,
        )
        .unwrap();
        store.stage_artifact(&artifact).await.unwrap();
        let mut metadata = write(
            RecordFamily::Artifact,
            artifact.metadata().artifact_id(),
            None,
            artifact.metadata().to_value(&l).unwrap(),
        );
        metadata.final_record = true;
        store
            .commit(&run.lease, transition("artifact", vec![metadata]))
            .await
            .unwrap();
        let policy = Policy::all();
        let inspector = Inspector::new(store.clone(), policy.clone());
        let host = context("host", None);
        let snapshot = inspector
            .open_snapshot(&host, RunSelector::Id(run.id), None)
            .await
            .unwrap();
        let reference = reference(
            &snapshot,
            RecordFamily::Artifact,
            artifact.metadata().artifact_id(),
        );
        retained(&inspector, &host, &snapshot, &reference, &artifact).await;
        denied(&store, &inspector, &host, &snapshot, &reference, &policy).await;
        let mut finish = transition("finish", vec![]);
        finish.next_status = Some(RunStatus::Succeeded);
        store.commit(&run.lease, finish).await.unwrap();
        store
            .expire_artifact(artifact.metadata(), "host", 20, 10)
            .await
            .unwrap();
        expiry(&inspector, &host, &snapshot, &reference, &policy).await;
    });
}

async fn original_limits(
    inspector: &Inspector,
    host: &InspectionContext,
    snapshot: &Snapshot,
    reference: &Reference,
    size: usize,
) {
    let ceiling = inspector.limits().max_document_bytes;
    for invalid in [0, ceiling + 1] {
        assert!(matches!(
            inspector.clone().with_original_artifact_limit(invalid),
            Err(InspectionError::InvalidRequest)
        ));
    }
    let limited = inspector
        .clone()
        .with_original_artifact_limit(size)
        .unwrap();
    for invalid in [0, size + 1] {
        assert_eq!(
            limited
                .read_original_artifact(host, snapshot, reference, invalid)
                .await
                .unwrap_err(),
            InspectionError::InvalidRequest
        );
    }
    assert!(matches!(
        limited
            .read_original_artifact(host, snapshot, reference, size - 1)
            .await
            .unwrap(),
        OriginalArtifactResult::Unavailable(UnavailableReason::TooLarge)
    ));
    let OriginalArtifactResult::Available(result) = limited
        .read_original_artifact(host, snapshot, reference, size)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(result.bytes(), b"\x6bblob-secret");
    assert_eq!(
        format!("{result:?}"),
        "OriginalArtifact { byte_length: 12, .. }"
    );
    original_ceiling(inspector, host, snapshot, reference, size).await;
}

async fn original_ceiling(
    inspector: &Inspector,
    host: &InspectionContext,
    snapshot: &Snapshot,
    reference: &Reference,
    size: usize,
) {
    let ceiling = inspector.limits().max_document_bytes;
    let large = inspector
        .clone()
        .with_original_artifact_limit(ceiling)
        .unwrap();
    assert!(matches!(
        large
            .read_original_artifact(host, snapshot, reference, ceiling)
            .await
            .unwrap(),
        OriginalArtifactResult::Available(_)
    ));
    assert_eq!(
        large
            .read_content(
                host,
                snapshot,
                reference,
                ContentKind::ArtifactValue,
                ceiling
            )
            .await
            .unwrap_err(),
        InspectionError::InvalidRequest
    );
    assert_eq!(
        inspector
            .read_original_artifact(host, snapshot, reference, ceiling)
            .await
            .unwrap_err(),
        InspectionError::InvalidRequest
    );
    assert_eq!(
        inspector
            .read_original_artifact(host, snapshot, &snapshot.reference(), size)
            .await
            .unwrap_err(),
        InspectionError::InvalidRequest
    );
}

async fn retained(
    inspector: &Inspector,
    host: &InspectionContext,
    snapshot: &Snapshot,
    reference: &Reference,
    artifact: &PreparedArtifact,
) {
    original_limits(inspector, host, snapshot, reference, artifact.bytes().len()).await;
    let inspected = inspector
        .inspect_entity(host, snapshot, reference)
        .await
        .unwrap();
    assert_eq!(
        inspected.protection.artifact.as_ref().unwrap().value_type(),
        artifact.metadata().value_type()
    );
    assert_eq!(inspected.protection.labels, labels());
    assert!(!format!("{inspected:?}").contains("blob-secret"));
    assert!(matches!(
        inspector
            .read_content(host, snapshot, reference, ContentKind::ArtifactValue, 1)
            .await
            .unwrap(),
        ContentResult::Unavailable(UnavailableReason::TooLarge)
    ));
    let result = inspector
        .read_content(host, snapshot, reference, ContentKind::ArtifactValue, 65536)
        .await
        .unwrap();
    match result {
        ContentResult::Available(content) => {
            let ContentValue::Artifact(value) = content.value else {
                panic!("expected artifact");
            };
            assert_eq!(value.value, text("blob-secret"));
            assert_eq!(value.metadata, *artifact.metadata());
            assert_eq!(content.protection.labels, labels());
        },
        _ => panic!("expected retained artifact"),
    }
}

async fn denied(
    store: &Store,
    inspector: &Inspector,
    host: &InspectionContext,
    snapshot: &Snapshot,
    reference: &Reference,
    policy: &Policy,
) {
    policy.content.store(false, Ordering::SeqCst);
    store
        .connection
        .call(|db| db.execute_batch("DROP TABLE value_blobs"))
        .await
        .unwrap();
    assert!(
        inspector
            .inspect_entity(host, snapshot, reference)
            .await
            .is_ok()
    );
    assert!(
        !inspector
            .list_entities(
                host,
                snapshot,
                EntityKind::Records(RecordFamily::Artifact),
                PageRequest::new(1)
            )
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        inspector
            .read_content(host, snapshot, reference, ContentKind::ArtifactValue, 65536)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
}

async fn expiry(
    inspector: &Inspector,
    host: &InspectionContext,
    snapshot: &Snapshot,
    reference: &Reference,
    policy: &Policy,
) {
    let expired = inspector.refresh_snapshot(host, snapshot).await.unwrap();
    let expired_reference = expired.reference_for(reference.entity.clone());
    assert_eq!(
        inspector
            .inspect_entity(host, &expired, &expired_reference)
            .await
            .unwrap()
            .expired_at_ms,
        Some(20)
    );
    assert_eq!(
        inspector
            .inspect_entity(host, snapshot, reference)
            .await
            .unwrap()
            .expired_at_ms,
        None
    );
    assert!(
        inspector
            .follow_relations(
                host,
                snapshot,
                reference,
                RelationKind::Provenance,
                PageRequest::new(1)
            )
            .await
            .unwrap()
            .items
            .is_empty()
    );
    policy.content.store(true, Ordering::SeqCst);
    assert!(matches!(
        inspector
            .read_original_artifact(host, snapshot, reference, 65536)
            .await
            .unwrap(),
        OriginalArtifactResult::Unavailable(UnavailableReason::Expired)
    ));
    assert_eq!(
        inspector
            .read_original_artifact(host, &expired, reference, 65536)
            .await
            .unwrap_err(),
        InspectionError::InvalidReference
    );
    assert!(matches!(
        inspector
            .read_content(host, snapshot, reference, ContentKind::ArtifactValue, 65536)
            .await
            .unwrap(),
        ContentResult::Unavailable(UnavailableReason::Expired)
    ));
}

pub(super) async fn cross_run_artifact_contract(store: &Store) {
    let admitted = graph(store, "cross.artifact").await;
    let producer = run(store, &admitted, "producer").await;
    let consumer = run(store, &admitted, "consumer").await;
    let artifact = publish(store, &admitted, &producer).await;
    let binding_id = bind(store, &consumer, &artifact).await;
    let policy = Policy::all();
    let inspector = Inspector::new(store.clone(), policy.clone());
    let host = context("host", None);
    let snapshot = inspector
        .open_snapshot(&host, RunSelector::Id(consumer.id.clone()), None)
        .await
        .unwrap();
    let binding = reference(&snapshot, RecordFamily::Binding, binding_id);
    let selected = inspector
        .follow_relations(
            &host,
            &snapshot,
            &binding,
            RelationKind::SelectedArtifact,
            PageRequest::new(1),
        )
        .await
        .unwrap();
    assert_eq!(selected.items.len(), 1);
    let original = &selected.items[0].target;
    assert_eq!(original.run_id(), &producer.id);
    assert_eq!(original.position_number(), snapshot.position().number());
    let (origin_snapshot, metadata) = inspector.resolve_reference(&host, original).await.unwrap();
    read_origin(
        &inspector,
        &host,
        &origin_snapshot,
        original,
        &artifact,
        &metadata,
    )
    .await;
    check_caller(&inspector, &consumer, &snapshot, &binding, original).await;
    faults(
        &inspector,
        &host,
        &origin_snapshot,
        original,
        &policy,
        artifact.metadata().storage_reference().to_string(),
    )
    .await;
}

pub(super) async fn publish(
    store: &Store,
    admitted: &VerifiedExecutable<'_>,
    producer: &Run,
) -> PreparedArtifact {
    publish_value(
        store,
        admitted,
        producer,
        BuiltinType::String,
        text("cross-run secret"),
    )
    .await
}

#[actix::test]
async fn original_integer_preserves_bits_outside_the_json_safe_range() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let admitted = graph(&store, "integer.artifact").await;
    let owner = run(&store, &admitted, "integer").await;
    let artifact = publish_value(
        &store,
        &admitted,
        &owner,
        BuiltinType::Integer,
        Value::Integer(9_007_199_254_740_993),
    )
    .await;
    let policy = Policy::all();
    let inspector = Inspector::new(store, policy.clone());
    let host = context("host", None);
    let pin = inspector
        .open_snapshot(&host, RunSelector::Id(owner.id), None)
        .await
        .unwrap();
    let reference = reference(
        &pin,
        RecordFamily::Artifact,
        artifact.metadata().artifact_id(),
    );
    let read = || inspector.read_original_artifact(&host, &pin, &reference, 9);
    let OriginalArtifactResult::Available(value) = read().await.unwrap() else {
        panic!()
    };
    assert_eq!(value.bytes(), b"\x1b\x00\x20\x00\x00\x00\x00\x00\x01");
    *policy.hidden.lock().unwrap() = Some(reference.entity().clone());
    assert_eq!(read().await.unwrap_err(), InspectionError::Denied);
}

async fn publish_value(
    store: &Store,
    admitted: &VerifiedExecutable<'_>,
    producer: &Run,
    kind: BuiltinType,
    value: Value,
) -> PreparedArtifact {
    let before = store.inspection_position().await.unwrap();
    let l = Limits::default();
    let artifact = PreparedArtifact::new(
        admitted,
        ArtifactInput {
            producer: ArtifactProducer::RunInput {
                run_id: producer.id.clone(),
                extension_number: 0,
                port: "first".parse().unwrap(),
            },
            value_type: &ValueType::builtin(kind),
            value: &value,
            input_artifact_ids: vec![],
            security_labels: labels(),
            accepted_at: 1,
        },
        &l,
    )
    .unwrap();
    store.stage_artifact(&artifact).await.unwrap();
    let id = artifact.metadata().artifact_id();
    let mut accepted = write(
        RecordFamily::Artifact,
        id,
        None,
        artifact.metadata().to_value(&l).unwrap(),
    );
    accepted.final_record = true;
    store
        .commit(&producer.lease, transition("accepted", vec![accepted]))
        .await
        .unwrap();
    assert_eq!(
        store
            .inspection_artifact_origin(&before, id)
            .await
            .unwrap_err(),
        StoreError::Missing
    );
    artifact
}

async fn bind(store: &Store, consumer: &Run, artifact: &PreparedArtifact) -> String {
    let l = Limits::default();
    let id = artifact.metadata().artifact_id();
    let binding_id = format!("{}:work:x", consumer.root);
    store
        .commit(
            &consumer.lease,
            transition(
                "select",
                vec![write(
                    RecordFamily::Binding,
                    &binding_id,
                    None,
                    object([
                        ("state", text("value")),
                        ("artifact_id", text(id)),
                        ("selected_edge", text("right")),
                        ("influence_labels", labels().to_value(&l).unwrap()),
                    ]),
                )],
            ),
        )
        .await
        .unwrap();
    binding_id
}

async fn read_origin(
    inspector: &Inspector,
    host: &InspectionContext,
    origin_snapshot: &Snapshot,
    original: &Reference,
    artifact: &PreparedArtifact,
    metadata: &EntityInspection,
) {
    assert_eq!(
        metadata.protection.artifact.as_ref().unwrap(),
        artifact.metadata()
    );
    assert_eq!(metadata.protection.labels, labels());
    let before = inspector.store.inspection_position().await.unwrap();
    let OriginalArtifactResult::Available(result) = inspector
        .read_original_artifact(host, origin_snapshot, original, artifact.bytes().len())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(result.bytes(), artifact.bytes());
    assert_eq!(
        result.protection.artifact.as_ref(),
        Some(artifact.metadata())
    );
    assert_eq!(result.protection.labels, labels());
    assert_eq!(before, inspector.store.inspection_position().await.unwrap());
    assert!(matches!(
        inspector
            .read_content(
                host,
                origin_snapshot,
                original,
                ContentKind::ArtifactValue,
                65536
            )
            .await
            .unwrap(),
        ContentResult::Available(_)
    ));
}

async fn check_caller(
    inspector: &Inspector,
    consumer: &Run,
    snapshot: &Snapshot,
    binding: &Reference,
    original: &Reference,
) {
    let caller = context("self", Some(consumer.id.clone()));
    assert!(
        inspector
            .follow_relations(
                &caller,
                snapshot,
                binding,
                RelationKind::SelectedArtifact,
                PageRequest::new(1)
            )
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        inspector
            .resolve_reference(&caller, original)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
}

async fn faults(
    inspector: &Inspector,
    host: &InspectionContext,
    origin_snapshot: &Snapshot,
    original: &Reference,
    policy: &Policy,
    storage: String,
) {
    use crate::store::db::params;
    let corrupt = storage.clone();
    let read = || inspector.read_original_artifact(host, origin_snapshot, original, 65536);
    inspector
        .store
        .connection
        .call(move |db| {
            db.execute(
                "UPDATE value_blobs SET value_bytes=?2 WHERE blob_digest=?1",
                params![corrupt, vec![0u8]],
            )
        })
        .await
        .unwrap();
    assert_eq!(read().await.unwrap_err(), InspectionError::Corrupt);
    assert_eq!(
        inspector
            .read_content(
                host,
                origin_snapshot,
                original,
                ContentKind::ArtifactValue,
                65536
            )
            .await
            .unwrap_err(),
        InspectionError::Corrupt
    );
    policy.content.store(false, Ordering::SeqCst);
    assert_eq!(read().await.unwrap_err(), InspectionError::Denied);
    assert_eq!(
        inspector
            .read_content(
                host,
                origin_snapshot,
                original,
                ContentKind::ArtifactValue,
                65536
            )
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    policy.content.store(true, Ordering::SeqCst);
    missing(
        &inspector.store,
        inspector,
        host,
        origin_snapshot,
        original,
        storage,
    )
    .await;
}

async fn missing(
    store: &Store,
    inspector: &Inspector,
    host: &InspectionContext,
    origin_snapshot: &Snapshot,
    original: &Reference,
    storage: String,
) {
    use crate::store::db::params;
    store
        .connection
        .call(move |db| {
            db.execute(
                "DELETE FROM value_blobs WHERE blob_digest=?1",
                params![storage],
            )
        })
        .await
        .unwrap();
    assert!(matches!(
        inspector
            .read_original_artifact(host, origin_snapshot, original, 65536)
            .await
            .unwrap(),
        OriginalArtifactResult::Unavailable(UnavailableReason::NotRetained)
    ));
    assert!(matches!(
        inspector
            .read_content(
                host,
                origin_snapshot,
                original,
                ContentKind::ArtifactValue,
                65536
            )
            .await
            .unwrap(),
        ContentResult::Unavailable(UnavailableReason::NotRetained)
    ));
    assert!(
        inspector
            .inspect_entity(host, origin_snapshot, original)
            .await
            .is_ok()
    );
}
