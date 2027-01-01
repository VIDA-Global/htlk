use super::*;

async fn consumer(store: &Store, producer: &RunLease) -> RunLease {
    let fingerprint = store
        .run_header(producer.run_id())
        .await
        .unwrap()
        .fingerprint;
    let limits = &Limits::default();
    let run = RunId::new("consumer".into(), limits).unwrap();
    store
        .create_run(RunSeed {
            root_scope: ScopeInstanceId::root(&run, limits).unwrap(),
            run_id: run.clone(),
            fingerprint,
            actor: "host".into(),
            causation: "consume".into(),
            timestamp_ms: 1,
        })
        .await
        .unwrap();
    store.acquire(&run, "reader".into(), 1, 100).await.unwrap()
}

#[actix::test]
async fn expired_manifest_reference_rolls_back_the_entire_batch() {
    let (store, artifact, lease) = published().await;
    check_expired_reference(&store, &artifact, &lease).await;
}

#[cfg(feature = "postgres")]
#[actix::test]
async fn grouped_checkpoint_writes_cannot_revive_expired_inputs() {
    let (store, artifact, lease) = publication::postgres_input("expired").await;
    store.stage_artifact(&artifact).await.unwrap();
    store
        .commit(&lease, transition("publish", vec![write(&artifact)]))
        .await
        .unwrap();
    check_expired_reference(&store, &artifact, &lease).await;
}

async fn check_expired_reference(store: &Store, artifact: &PreparedArtifact, producer: &RunLease) {
    finish(store, producer).await;
    assert_eq!(
        store
            .expire_artifact(artifact.metadata(), "owner", 5, 0)
            .await
            .unwrap(),
        RetentionDisposition::Expired { at_ms: 5 }
    );
    let lease = consumer(store, producer).await;
    let before = store.run_header(lease.run_id()).await.unwrap();
    let position = store.inspection_position().await.unwrap();
    let field = |k: &str, v| Value::Map(Map::try_from_entries([(k.into(), v)]).unwrap());
    let entry = field(
        "artifact_id",
        Value::Text(artifact.metadata().artifact_id().to_string()),
    );
    let mut state = RecordWrite {
        key: RecordKey {
            family: RecordFamily::Scope,
            id: before.root_scope.to_string(),
        },
        expected_revision: None,
        payload: Value::Null,
        final_record: false,
    };
    let open = transition("open", vec![state.clone()]);
    state.expected_revision = Some(1);
    state.payload = field("inputs", field("value", entry));
    let batch = PureBatch {
        sequence: before.sequence,
        observed: 6,
        deadline: 80,
        steps: vec![open, transition("consume", vec![state])],
        blobs: vec![],
    };
    assert_eq!(
        store.commit_pure_batch(&lease, batch).await,
        Err(StoreError::Expired)
    );
    assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
    assert_eq!(store.inspection_position().await.unwrap(), position);
}

#[actix::test]
async fn nested_references_protect_artifacts_until_the_consumers_own_audit_window_ends() {
    let (store, artifact, producer) = published().await;
    let consumer = consumer(&store, &producer).await;
    let reference = Value::Text(artifact.metadata().artifact_id().to_string());
    let inputs = Value::Array(vec![Value::Null, reference]);
    let evidence = RecordWrite {
        key: RecordKey {
            family: RecordFamily::Observation,
            id: "inputs".into(),
        },
        expected_revision: None,
        final_record: true,
        payload: Value::Map(Map::try_from_entries([("sources".into(), inputs)]).unwrap()),
    };
    store
        .commit(&consumer, transition("link", vec![evidence]))
        .await
        .unwrap();
    finish(&store, &producer).await;
    let expire = |now| store.expire_artifact(artifact.metadata(), "owner", now, 5);
    assert_eq!(expire(6).await.unwrap(), RetentionDisposition::Protected);
    let mut end = transition("done", vec![]);
    end.context.timestamp_ms = 7;
    end.next_status = Some(RunStatus::Succeeded);
    store.commit(&consumer, end).await.unwrap();
    assert_eq!(expire(11).await.unwrap(), RetentionDisposition::Protected);
    assert_eq!(store.collect_garbage(None, 2).await.unwrap().removed, 0);
    assert_eq!(
        expire(12).await.unwrap(),
        RetentionDisposition::Expired { at_ms: 12 }
    );
    assert_eq!(store.collect_garbage(None, 2).await.unwrap().removed, 1);
}

#[actix::test]
async fn expiry_requires_a_decodable_terminal_journal_boundary() {
    let (store, artifact, lease) = published().await;
    finish(&store, &lease).await;
    let original = store
        .connection
        .call(|db| {
            db.query_row(
                "SELECT payload FROM journal WHERE command_id='finish'",
                [],
                |row| row.get::<_, Vec<u8>>(0),
            )
        })
        .await
        .unwrap();
    let replace = async |payload: Vec<u8>| {
        store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE journal SET payload=?1 WHERE command_id='finish'",
                    [payload],
                )
            })
            .await
            .unwrap()
    };
    let expire = || store.expire_artifact(artifact.metadata(), "owner", 5, 0);
    for invalid in [
        Value::Null,
        Value::Array(vec![Value::Null; 3]),
        Value::Array(vec![
            Value::Null,
            Value::Null,
            Value::Array(vec![Value::Null; 2]),
        ]),
    ] {
        assert_eq!(
            replace(cbor::encode(&invalid, &Limits::default()).unwrap()).await,
            1
        );
        assert_eq!(expire().await, Err(StoreError::Corrupt));
        assert_eq!(store.collect_garbage(None, 2).await.unwrap().removed, 0);
    }
    assert_eq!(replace(original).await, 1);
    assert_eq!(
        expire().await.unwrap(),
        RetentionDisposition::Expired { at_ms: 5 }
    );
}

#[actix::test]
async fn invalid_saved_retention_never_defaults_to_a_shorter_deployment_window() {
    for duration in [None, Some(-1), Some(0), Some(10)] {
        let (store, artifact, lease) = published().await;
        let payload = duration.map_or(Value::Null, |ms| {
            Value::Map(
                Map::try_from_entries([("audit_retention_ms".into(), Value::Integer(ms))]).unwrap(),
            )
        });
        let mut end = transition(
            "finish",
            vec![RecordWrite {
                key: RecordKey {
                    family: RecordFamily::Usage,
                    id: "run".into(),
                },
                expected_revision: None,
                final_record: true,
                payload,
            }],
        );
        end.next_status = Some(RunStatus::Succeeded);
        store.commit(&lease, end).await.unwrap();
        let expire = |now, audit| store.expire_artifact(artifact.metadata(), "owner", now, audit);
        if duration == Some(10) {
            assert_eq!(
                expire(10, 0).await.unwrap(),
                RetentionDisposition::Protected
            );
            assert_eq!(
                expire(11, 11).await.unwrap(),
                RetentionDisposition::Protected
            );
            assert_eq!(
                expire(12, 11).await.unwrap(),
                RetentionDisposition::Expired { at_ms: 12 }
            );
        } else {
            assert_eq!(expire(12, 0).await, Err(StoreError::Corrupt));
            assert_eq!(store.collect_garbage(None, 2).await.unwrap().removed, 0);
        }
    }
}
