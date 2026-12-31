use super::*;
mod integrity;
mod publication;
mod retention;
use crate::{
    Authorization, HostContext, NativeRegistry, Runtime, RuntimeConfig, RuntimePolicy,
    artifact::ArtifactInput, failure::RuntimeFailure, identity::InvocationId,
    records::SecurityLabels,
};
use htlk_executable::{BuiltinType, Identifier, ValueType, cbor::Map};
use std::sync::Arc;

async fn setup() -> (SqliteStore, PreparedArtifact, RunLease) {
    let (store, [artifact], lease) = setup_many().await;
    (store, artifact, lease)
}

async fn setup_many<const N: usize>() -> (SqliteStore, [PreparedArtifact; N], RunLease) {
    let store = SqliteStore::in_memory(StoreConfig::default())
        .await
        .unwrap();
    setup_on(store).await
}

async fn setup_on<const N: usize>(store: Store) -> (Store, [PreparedArtifact; N], RunLease) {
    let (admitted, bytes) = registration::tests::executable();
    let l = Limits::default();
    store
        .store_graph(&admitted, &bytes, &Value::Null)
        .await
        .unwrap();
    let run = RunId::new("input-run".into(), &l).unwrap();
    store
        .create_run(RunSeed {
            root_scope: ScopeInstanceId::root(&run, &l).unwrap(),
            run_id: run.clone(),
            fingerprint: admitted.fingerprint(),
            actor: "host".into(),
            causation: "input".into(),
            timestamp_ms: 0,
        })
        .await
        .unwrap();
    let lease = store.acquire(&run, "owner".into(), 0, 100).await.unwrap();
    let artifacts = std::array::from_fn(|_| {
        PreparedArtifact::new(
            &admitted,
            ArtifactInput {
                producer: ArtifactProducer::RunInput {
                    run_id: run.clone(),
                    extension_number: 0,
                    port: "seed".parse().unwrap(),
                },
                value_type: &ValueType::builtin(BuiltinType::String),
                value: &Value::Text("protected".into()),
                input_artifact_ids: vec![],
                security_labels: SecurityLabels::new(vec!["protected".into()], &l).unwrap(),
                accepted_at: 1,
            },
            &l,
        )
        .unwrap()
    });
    (store, artifacts, lease)
}

fn write(artifact: &PreparedArtifact) -> RecordWrite {
    RecordWrite {
        key: RecordKey {
            family: RecordFamily::Artifact,
            id: artifact.metadata().artifact_id().to_string(),
        },
        expected_revision: None,
        final_record: true,
        payload: artifact.metadata().to_value(&Limits::default()).unwrap(),
    }
}

fn transition(command: &str, writes: Vec<RecordWrite>) -> Transition {
    Transition {
        context: TransitionContext {
            command_id: command.into(),
            actor: "host".into(),
            causation: "accept".into(),
            timestamp_ms: 1,
        },
        writes,
        next_status: None,
        root: None,
        expected_fingerprint: None,
    }
}

#[actix::test]
async fn expired_processing_rolls_back_the_entire_publication_on_the_storage_worker() {
    let (store, [artifact, _, _], lease) = setup_many().await;
    let before = store.inspection_position().await.unwrap();
    let id = artifact.metadata().artifact_id();
    let transition = transition("expired", vec![write(&artifact)]);
    let expired = Some(std::time::Instant::now());
    assert!(matches!(
        store
            .commit_execution(&lease, transition, None, vec![artifact], expired)
            .await,
        Err(StoreError::Deadline(FailureCode::Budget))
    ));
    assert_eq!(before, store.inspection_position().await.unwrap());
    assert!(matches!(
        store.artifact_metadata(id).await,
        Err(StoreError::Missing)
    ));
}

#[actix::test]
async fn accepting_transaction_rolls_back_blob_with_failed_publication() {
    let (store, [artifact, retry, duplicate], lease) = setup_many().await;
    let before = store.run_header(lease.run_id()).await.unwrap();
    let position = store.inspection_position().await.unwrap();
    let artifact_id = artifact.metadata().artifact_id();
    let reference = artifact.metadata().storage_reference();
    store.connection.call::<_, StoreError>(|db| {
            db.execute_batch("CREATE TRIGGER reject_artifact_outbox BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT,'injected publication failure'); END")?;
            Ok(())
        }).await.unwrap();
    let decision = || transition("accept-blob", vec![write(&duplicate)]);
    assert!(
        store
            .commit_with_artifacts(&lease, decision(), None, vec![artifact])
            .await
            .is_err()
    );
    assert!(matches!(
        store.artifact_metadata(artifact_id).await,
        Err(StoreError::Missing)
    ));
    assert!(matches!(
        store
            .artifact_bytes_limited(artifact_id, reference, 1024)
            .await,
        Err(StoreError::Missing)
    ));
    assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
    assert_eq!(store.inspection_position().await.unwrap(), position);
    store
        .connection
        .call::<_, StoreError>(|db| {
            db.execute_batch("DROP TRIGGER reject_artifact_outbox")?;
            Ok(())
        })
        .await
        .unwrap();
    let receipt = store
        .commit_with_artifacts(&lease, decision(), None, vec![retry])
        .await
        .unwrap();
    let writes = store.write_metrics();
    let expected = duplicate.bytes().to_vec();
    assert_eq!(
        store
            .commit_with_artifacts(&lease, decision(), None, vec![duplicate])
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(store.write_metrics(), writes);
    assert_eq!(
        store.artifact_bytes(artifact_id, reference).await.unwrap(),
        expected
    );
}

#[test]
fn metadata_requires_staged_bytes_and_is_immutable_after_atomic_publication() {
    actix::System::new().block_on(async {
        let (store, artifact, lease) = setup().await;
        assert_eq!(
            store
                .commit(&lease, transition("accept", vec![write(&artifact)]))
                .await,
            Err(StoreError::Missing)
        );
        store.stage_artifact(&artifact).await.unwrap();
        assert!(matches!(
            store
                .artifact_metadata(artifact.metadata().artifact_id())
                .await,
            Err(StoreError::Missing)
        ));
        let mut mutable = write(&artifact);
        mutable.final_record = false;
        assert_eq!(
            store
                .commit(&lease, transition("mutable", vec![mutable]))
                .await,
            Err(StoreError::Terminal)
        );
        store
            .commit(&lease, transition("accept", vec![write(&artifact)]))
            .await
            .unwrap();
        assert_eq!(
            store
                .artifact_metadata(artifact.metadata().artifact_id())
                .await
                .unwrap(),
            *artifact.metadata()
        );
        assert_eq!(
            store
                .commit(&lease, transition("overwrite", vec![write(&artifact)]))
                .await,
            Err(StoreError::Terminal)
        );
    });
}

#[test]
fn recovery_rebuilds_producer_slots_from_canonical_metadata_and_rejects_bad_bytes() {
    actix::System::new().block_on(async {
        let (store, artifact, lease) = setup().await;
        store.stage_artifact(&artifact).await.unwrap();
        store
            .commit(&lease, transition("accept", vec![write(&artifact)]))
            .await
            .unwrap();
        store
            .connection
            .call(|db| db.execute("DELETE FROM artifact_producers", []))
            .await
            .unwrap();
        let before = store.run_header(lease.run_id()).await.unwrap();
        store
            .recover_artifacts(&lease, vec![], 1, None, Default::default())
            .await
            .unwrap();
        let port = store
            .connection
            .call(|db| {
                db.query_row("SELECT port FROM artifact_producers", [], |r| {
                    r.get::<_, String>(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(port, "seed");
        assert_eq!(
            store.run_header(lease.run_id()).await.unwrap(),
            before,
            "index rebuilding cannot replace committed history"
        );
        store
            .connection
            .call(|db| db.execute("UPDATE value_blobs SET value_bytes=x'00'", []))
            .await
            .unwrap();
        assert_eq!(
            store
                .recover_artifacts(&lease, vec![], 1, None, Default::default())
                .await,
            Err(StoreError::Corrupt)
        );
    })
}

struct Policy(bool);

impl RuntimePolicy for Policy {
    fn authorize(&self, _: &HostContext, _: Authorization<'_>) -> Result<(), RuntimeFailure> {
        if self.0 {
            Ok(())
        } else {
            Err(RuntimeFailure::new(FailureCode::Policy))
        }
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }
}

#[test]
fn corruption_is_detected_but_denied_reads_do_not_load_blob_bytes() {
    actix::System::new().block_on(async {
        let (store, artifact, lease) = setup().await;
        store.stage_artifact(&artifact).await.unwrap();
        store
            .commit(&lease, transition("accept", vec![write(&artifact)]))
            .await
            .unwrap();
        store
            .connection
            .call(|db| db.execute("UPDATE value_blobs SET value_bytes=x'00'", []))
            .await
            .unwrap();
        let registry = Arc::new(NativeRegistry::new(&Limits::default()).unwrap());
        let context = HostContext::new("reader".into(), &Limits::default()).unwrap();
        let denied = Runtime::new(
            store.clone(),
            registry.clone(),
            Arc::new(Policy(false)),
            RuntimeConfig::default(),
        )
        .unwrap();
        assert_eq!(
            denied
                .read_artifact(&context, artifact.metadata().artifact_id())
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::Policy
        );
        let allowed = Runtime::new(
            store.clone(),
            registry,
            Arc::new(Policy(true)),
            RuntimeConfig::default(),
        )
        .unwrap();
        assert_eq!(
            allowed
                .read_artifact(&context, artifact.metadata().artifact_id())
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::Digest
        );
        assert_eq!(
            store.stage_artifact(&artifact).await,
            Err(StoreError::Corrupt)
        );
    });
}

fn node_output(input: &PreparedArtifact, invocation: InvocationId, port: &str) -> PreparedArtifact {
    let (admitted, _) = registration::tests::executable();
    PreparedArtifact::new(
        &admitted,
        ArtifactInput {
            producer: ArtifactProducer::NodeOutput {
                invocation_id: invocation,
                port: port.parse().unwrap(),
            },
            value_type: input.metadata().value_type(),
            value: &Value::Text("protected".into()),
            input_artifact_ids: vec![input.metadata().artifact_id()],
            security_labels: input.metadata().security_labels().clone(),
            accepted_at: 1,
        },
        &Limits::default(),
    )
    .unwrap()
}

fn success_payload(output: &PreparedArtifact) -> Value {
    let output_manifest = Value::Map(
        Map::try_from_entries([(
            "value".into(),
            Value::Map(
                Map::try_from_entries([
                    ("state".into(), Value::Text("value".into())),
                    (
                        "artifact_id".into(),
                        Value::Text(output.metadata().artifact_id().to_string()),
                    ),
                ])
                .unwrap(),
            ),
        )])
        .unwrap(),
    );
    Value::Map(
        Map::try_from_entries([
            ("status".into(), Value::Text("succeeded".into())),
            ("outputs".into(), output_manifest),
        ])
        .unwrap(),
    )
}

async fn reject_failed(
    store: &SqliteStore,
    lease: &RunLease,
    node: &RecordWrite,
    output: &PreparedArtifact,
) {
    assert_eq!(
        store
            .commit(lease, transition("node", vec![node.clone(), write(output)]))
            .await,
        Err(StoreError::Corrupt)
    );
    assert_eq!(
        store.record(lease.run_id(), &node.key).await,
        Err(StoreError::Missing)
    );
    assert!(matches!(
        store
            .artifact_metadata(output.metadata().artifact_id())
            .await,
        Err(StoreError::Missing)
    ));
}

async fn publish(
    store: &SqliteStore,
    lease: &RunLease,
    node: &RecordWrite,
    output: &PreparedArtifact,
) {
    assert_eq!(
        store
            .commit(lease, transition("incomplete", vec![node.clone()]))
            .await,
        Err(StoreError::Missing)
    );
    assert_eq!(
        store.record(lease.run_id(), &node.key).await,
        Err(StoreError::Missing)
    );
    store
        .commit(lease, transition("node", vec![node.clone(), write(output)]))
        .await
        .unwrap();
    assert_eq!(
        store
            .record(lease.run_id(), &node.key)
            .await
            .unwrap()
            .payload,
        node.payload
    );
}

#[test]
fn failed_invocation_cannot_publish_outputs_and_success_publishes_metadata_together() {
    actix::System::new().block_on(async {
        let (store, input, lease) = setup().await;
        store.stage_artifact(&input).await.unwrap();
        store
            .commit(&lease, transition("input", vec![write(&input)]))
            .await
            .unwrap();
        let invocation = InvocationId::new(
            ScopeInstanceId::root(lease.run_id(), &Limits::default()).unwrap(),
            &"work".parse().unwrap(),
            &Limits::default(),
        )
        .unwrap();
        let output = node_output(&input, invocation, "value");
        store.stage_artifact(&output).await.unwrap();
        let mut node = RecordWrite {
            key: RecordKey {
                family: RecordFamily::Invocation,
                id: invocation.to_string(),
            },
            expected_revision: None,
            final_record: true,
            payload: Value::Map(
                Map::try_from_entries([("status".into(), Value::Text("failed".into()))]).unwrap(),
            ),
        };
        reject_failed(&store, &lease, &node, &output).await;
        node.payload = success_payload(&output);
        publish(&store, &lease, &node, &output).await;
        let extra = node_output(&input, invocation, "extra");
        store.stage_artifact(&extra).await.unwrap();
        assert_eq!(
            store
                .commit(&lease, transition("extra-output", vec![write(&extra)]))
                .await,
            Err(StoreError::Corrupt)
        );
        assert_eq!(
            store
                .artifact_metadata(output.metadata().artifact_id())
                .await
                .unwrap()
                .input_artifact_ids(),
            &[input.metadata().artifact_id()]
        );
    });
}

#[test]
fn producer_slot_cannot_be_reused_for_different_content() {
    actix::System::new().block_on(async {
        let (store, original, lease) = setup().await;
        store.stage_artifact(&original).await.unwrap();
        store
            .commit(&lease, transition("first", vec![write(&original)]))
            .await
            .unwrap();
        let (admitted, _) = registration::tests::executable();
        let changed = PreparedArtifact::new(
            &admitted,
            ArtifactInput {
                producer: original.metadata().producer().clone(),
                value_type: original.metadata().value_type(),
                value: &Value::Text("changed".into()),
                input_artifact_ids: vec![],
                security_labels: original.metadata().security_labels().clone(),
                accepted_at: 1,
            },
            &Limits::default(),
        )
        .unwrap();
        store.stage_artifact(&changed).await.unwrap();
        assert_eq!(
            store
                .commit(&lease, transition("replacement", vec![write(&changed)]))
                .await,
            Err(StoreError::Corrupt)
        );
        assert!(matches!(
            store
                .artifact_metadata(changed.metadata().artifact_id())
                .await,
            Err(StoreError::Missing)
        ));
        assert_eq!(
            store
                .artifact_metadata(original.metadata().artifact_id())
                .await
                .unwrap(),
            *original.metadata()
        );
    });
}
