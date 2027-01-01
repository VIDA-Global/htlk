use super::*;

fn invocation(lease: &RunLease, name: &str) -> InvocationId {
    let limits = Limits::default();
    let scope = ScopeInstanceId::root(lease.run_id(), &limits).unwrap();
    InvocationId::new(scope, &name.parse().unwrap(), &limits).unwrap()
}

fn node(id: InvocationId, payload: Value) -> RecordWrite {
    RecordWrite {
        key: RecordKey {
            family: RecordFamily::Invocation,
            id: id.to_string(),
        },
        expected_revision: None,
        final_record: true,
        payload,
    }
}

fn manifest(entry: &str) -> Value {
    let text = format!(r#"{{"status":"succeeded","outputs":{{"value":{entry}}}}}"#);
    htlk_executable::JsonDocument::new(text.as_bytes(), &Limits::default())
        .unwrap()
        .value()
        .clone()
}

#[actix::test]
async fn invalid_producer_evidence_rolls_back_metadata_and_allows_exact_slot_retry() {
    let (store, input, lease) = setup().await;
    exercise_producer(store, input, lease).await;
}

#[cfg(feature = "postgres")]
pub(super) async fn postgres_input(schema: &str) -> (Store, PreparedArtifact, RunLease) {
    let mut config = PostgresConfig::new(std::env::var("HTLK_TEST_POSTGRES_URL").unwrap());
    config.schema = format!("htlk_{schema}_{}", std::process::id());
    let store = PostgresStore::initialize(config, Default::default())
        .await
        .unwrap();
    let (store, [input], lease) = setup_on(store.into()).await;
    (store, input, lease)
}

#[cfg(feature = "postgres")]
#[actix::test]
async fn postgres_artifact_evidence_checks_links_and_restores_only_derived_slots() {
    let (store, input, lease) = postgres_input("evidence").await;
    exercise_producer(store.clone(), input, lease.clone()).await;
    store.verify_artifacts(&lease, vec![], 1).await.unwrap();
    store
        .connection
        .call(|db| {
            db.execute_batch("DELETE FROM artifact_producers WHERE producer_kind='node_output'")
        })
        .await
        .unwrap();
    assert!(matches!(
        store.verify_artifacts(&lease, vec![], 1).await,
        Err(StoreError::Corrupt)
    ));
    store
        .recover_artifacts(&lease, vec![], 1, None, Default::default())
        .await
        .unwrap();
    store.verify_artifacts(&lease, vec![], 1).await.unwrap();
    store
        .connection
        .call(|db| db.execute_batch("UPDATE value_blobs SET value_bytes=decode('f6','hex')"))
        .await
        .unwrap();
    assert!(
        store
            .recover_artifacts(&lease, vec![], 1, None, Default::default())
            .await
            .is_err()
    );
}

async fn exercise_producer(store: Store, input: PreparedArtifact, lease: RunLease) {
    let id = invocation(&lease, "work");
    let output = node_output(&input, id, "value");
    store.stage_artifact(&output).await.unwrap();
    let success = node(id, success_payload(&output));
    let before = store.run_header(lease.run_id()).await.unwrap();
    let missing = transition("node", vec![success.clone(), write(&output)]);
    assert_eq!(
        store.commit(&lease, missing).await,
        Err(StoreError::Missing)
    );
    assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
    store.stage_artifact(&input).await.unwrap();
    store
        .commit(&lease, transition("input", vec![write(&input)]))
        .await
        .unwrap();
    let mut provisional = success.clone();
    provisional.final_record = false;
    reject_failed(&store, &lease, &provisional, &output).await;
    let id_text = output.metadata().artifact_id().to_string();
    let no_outputs = Value::Map(
        Map::try_from_entries([("status".into(), Value::Text("succeeded".into()))]).unwrap(),
    );
    for payload in [
        Value::Null,
        no_outputs,
        manifest("null"),
        manifest("{}"),
        manifest(&format!(
            r#"{{"state":"absent","artifact_id":"{id_text}"}}"#
        )),
        success_payload(&input),
    ] {
        reject_failed(&store, &lease, &node(id, payload), &output).await;
    }
    publish(&store, &lease, &success, &output).await;
}

#[actix::test]
async fn a_success_manifest_cannot_pass_off_another_producers_bytes_as_its_own() {
    let (store, input, lease) = setup().await;
    store.stage_artifact(&input).await.unwrap();
    store
        .commit(&lease, transition("input", vec![write(&input)]))
        .await
        .unwrap();
    let first = invocation(&lease, "first");
    let output = node_output(&input, first, "value");
    store.stage_artifact(&output).await.unwrap();
    publish(
        &store,
        &lease,
        &node(first, success_payload(&output)),
        &output,
    )
    .await;
    let second = invocation(&lease, "second");
    let artifact = output.metadata().artifact_id();
    let before = store.run_header(lease.run_id()).await.unwrap();
    for payload in [
        Value::Map(
            Map::try_from_entries([("status".into(), Value::Text("succeeded".into()))]).unwrap(),
        ),
        success_payload(&input),
        success_payload(&output),
        manifest("null"),
        manifest(r#"{"state":"value"}"#),
        manifest(&format!(
            r#"{{"state":"absent","artifact_id":"{artifact}"}}"#
        )),
        manifest(&format!(
            r#"{{"state":"value","artifact_id":"{artifact}","extra":true}}"#
        )),
    ] {
        let invalid = transition("second", vec![node(second, payload)]);
        assert_eq!(
            store.commit(&lease, invalid).await,
            Err(StoreError::Corrupt)
        );
        assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
    }
    let absent = node(second, manifest(r#"{"state":"absent"}"#));
    store
        .commit(&lease, transition("second", vec![absent.clone()]))
        .await
        .unwrap();
    assert_eq!(
        store
            .record(lease.run_id(), &absent.key)
            .await
            .unwrap()
            .payload,
        absent.payload
    );
}

#[actix::test]
async fn matching_output_bytes_do_not_authorize_provisional_or_rekeyed_metadata() {
    let (store, input, lease) = setup().await;
    store.stage_artifact(&input).await.unwrap();
    store
        .commit(&lease, transition("input", vec![write(&input)]))
        .await
        .unwrap();
    let owner = invocation(&lease, "work");
    let output = node_output(&input, owner, "value");
    store.stage_artifact(&output).await.unwrap();
    let success = node(owner, success_payload(&output));
    publish(&store, &lease, &success, &output).await;
    let run = lease.run_id().clone();
    let original = output.metadata().artifact_id().to_string();
    let other = Digest::from_bytes([17; 32]).to_string();
    let forged = node(
        owner,
        manifest(&format!(r#"{{"state":"value","artifact_id":"{other}"}}"#)),
    );
    store.connection.call(move |db| -> Result<_,StoreError> {
        for (key,final_record,proposal) in [(&original,false,&success),(&other,true,&forged)] {
            let tx = db.transaction()?;
            assert_eq!(tx.execute(
                "UPDATE record_heads SET record_id=?1,final=?2 WHERE family='artifact' AND record_id=?3",
                params![key,final_record,original],
            )?,1);
            assert_eq!(check_output_publication(&tx,&run,std::slice::from_ref(proposal),&Limits::default()),Err(StoreError::Corrupt));
        }
        let tx = db.transaction()?;
        check_output_publication(&tx,&run,&[success],&Limits::default())
    }).await.unwrap();
}

fn altered(input: &PreparedArtifact, field: &str, replacement: Value) -> RecordWrite {
    let mut record = write(input);
    let Value::Map(fields) = &record.payload else {
        panic!()
    };
    let entries = fields.iter().map(|(key, value)| {
        let chosen = if key == field {
            &replacement
        } else {
            value
        };
        (key.to_owned(), chosen.clone())
    });
    record.payload = Value::Map(Map::try_from_entries(entries).unwrap());
    record
}

#[actix::test]
async fn staged_bytes_cannot_authorize_an_unknown_profile_foreign_run_or_invented_input_lineage() {
    let (store, input, lease) = setup().await;
    store.stage_artifact(&input).await.unwrap();
    let limits = Limits::default();
    let foreign = PreparedArtifact::new(
        &registration::tests::executable().0,
        ArtifactInput {
            producer: ArtifactProducer::RunInput {
                run_id: RunId::new("another-run".into(), &limits).unwrap(),
                extension_number: 0,
                port: "seed".parse().unwrap(),
            },
            value_type: input.metadata().value_type(),
            value: &Value::Text("protected".into()),
            input_artifact_ids: vec![],
            security_labels: input.metadata().security_labels().clone(),
            accepted_at: 1,
        },
        &limits,
    )
    .unwrap();
    assert_eq!(foreign.bytes(), input.bytes());
    let lineage = Value::Array(vec![Value::Text(
        foreign.metadata().artifact_id().to_string(),
    )]);
    let unknown = Value::Text(Digest::from_bytes([0; 32]).to_string());
    let before = store.run_header(lease.run_id()).await.unwrap();
    for (bad, error) in [
        (write(&foreign), StoreError::Corrupt),
        (
            altered(&input, "input_artifact_ids", lineage),
            StoreError::Corrupt,
        ),
        (
            altered(&input, "validation_profile", unknown),
            StoreError::Missing,
        ),
    ] {
        let key = bad.key.clone();
        assert_eq!(
            store.commit(&lease, transition("input", vec![bad])).await,
            Err(error)
        );
        assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
        assert_eq!(
            store.record(lease.run_id(), &key).await,
            Err(StoreError::Missing)
        );
    }
    store
        .commit(&lease, transition("input", vec![write(&input)]))
        .await
        .unwrap();
    assert_eq!(
        &store
            .artifact_metadata(input.metadata().artifact_id())
            .await
            .unwrap(),
        input.metadata()
    );
}

#[actix::test]
async fn input_metadata_is_final_and_bound_to_the_exact_run_and_storage_identity() {
    let (store, input, lease) = setup().await;
    store.stage_artifact(&input).await.unwrap();
    let mut provisional = write(&input);
    provisional.final_record = false;
    let mut wrong_id = write(&input);
    wrong_id.key.id = "different".into();
    let before = store.run_header(lease.run_id()).await.unwrap();
    for (record, error) in [
        (provisional, StoreError::Terminal),
        (wrong_id, StoreError::Corrupt),
    ] {
        assert_eq!(
            store
                .commit(&lease, transition("input", vec![record]))
                .await,
            Err(error)
        );
        assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
    }
    store
        .commit(&lease, transition("input", vec![write(&input)]))
        .await
        .unwrap();
    let mut overwrite = write(&input);
    overwrite.expected_revision = Some(1);
    assert_eq!(
        store
            .commit(&lease, transition("overwrite", vec![overwrite]))
            .await,
        Err(StoreError::Terminal)
    );
}

#[cfg(feature = "postgres")]
#[actix::test]
async fn ordered_publication_requires_unique_final_claims_from_the_exact_producer() {
    let (_, input, lease) = setup().await;
    let owner = invocation(&lease, "owner");
    let other = invocation(&lease, "other");
    let output = node_output(&input, owner, "value");
    let wrong_port = node_output(&input, owner, "another");
    let success = node(owner, success_payload(&output));
    let metadata = write(&output);
    let mut provisional = metadata.clone();
    provisional.final_record = false;
    let mut pending = success.clone();
    pending.final_record = false;
    let mut replacement = metadata.clone();
    replacement.expected_revision = Some(1);
    let mut rekeyed = metadata.clone();
    rekeyed.key = write(&wrong_port).key;
    let malformed = Value::Map(
        Map::try_from_entries([
            ("status".into(), Value::Text("succeeded".into())),
            ("outputs".into(), Value::Null),
        ])
        .unwrap(),
    );
    let limits = Limits::default();
    for writes in [
        vec![success.clone()],
        vec![success.clone(), provisional],
        vec![pending, metadata.clone()],
        vec![success.clone(), replacement],
        vec![node(owner, Value::Null), metadata.clone()],
        vec![node(owner, malformed)],
        vec![node(owner, success_payload(&input)), write(&input)],
        vec![node(other, success_payload(&output)), metadata.clone()],
        vec![
            node(owner, success_payload(&wrong_port)),
            write(&wrong_port),
        ],
        vec![
            success.clone(),
            node(other, success_payload(&output)),
            metadata.clone(),
        ],
        vec![node(owner, success_payload(&wrong_port)), rekeyed],
    ] {
        assert!(OutputGroup::default().add(&writes, &limits).is_none());
    }
    let mut group = OutputGroup::default();
    let pair = [success, metadata];
    group.add(&pair, &limits).unwrap();
    assert!(group.add(&pair, &limits).is_none());
    assert_eq!(group.outputs.len(), 1);
    assert_eq!(
        group.outputs[0].id,
        output.metadata().artifact_id().to_string()
    );
}

#[cfg(feature = "postgres")]
#[actix::test]
async fn ordered_group_checks_parent_at_each_prefix_and_rolls_back_on_miss() {
    let (store, input, lease) = postgres_input("group").await;
    store.stage_artifact(&input).await.unwrap();
    store
        .commit(&lease, transition("input", vec![write(&input)]))
        .await
        .unwrap();
    let first = invocation(&lease, "first");
    let one = node_output(&input, first, "value");
    let second = invocation(&lease, "second");
    let two = node_output(&one, second, "value");
    let steps = vec![
        transition(
            "first",
            vec![node(first, success_payload(&one)), write(&one)],
        ),
        transition(
            "second",
            vec![node(second, success_payload(&two)), write(&two)],
        ),
    ];
    let mut group = OutputGroup::default();
    for step in &steps {
        group.add(&step.writes, &Limits::default()).unwrap();
    }
    assert_eq!(group.outputs.len(), 2);
    assert_eq!(group.parents.len(), 1);
    let header = store.run_header(lease.run_id()).await.unwrap();
    let batch = |steps| PureBatch {
        sequence: header.sequence,
        observed: 1,
        deadline: 80,
        steps,
        blobs: vec![
            node_output(&input, first, "value"),
            node_output(&one, second, "value"),
        ],
    };
    let reversed = steps.iter().rev().cloned().collect();
    assert_eq!(
        store.commit_pure_batch(&lease, batch(reversed)).await,
        Err(StoreError::Missing)
    );
    assert_eq!(store.run_header(lease.run_id()).await.unwrap(), header);
    store.commit_pure_batch(&lease, batch(steps)).await.unwrap();
    store.verify_artifacts(&lease, vec![], 1).await.unwrap();
}

#[cfg(feature = "postgres")]
async fn recovery_statements(store: &Store, lease: &RunLease) -> u64 {
    let count = async || {
        store
            .connection
            .read(|db| Ok::<_, StoreError>(db.postgres().unwrap().statements_issued()))
            .await
            .unwrap()
    };
    let before = count().await;
    store.verify_artifacts(lease, vec![], 1).await.unwrap();
    count().await - before
}

#[cfg(feature = "postgres")]
#[actix::test]
async fn postgres_artifact_evidence_validates_the_last_page_and_binds_the_accepted_metadata() {
    let (store, input, lease) = postgres_input("paged").await;
    store.stage_artifact(&input).await.unwrap();
    store
        .commit(&lease, transition("input", vec![write(&input)]))
        .await
        .unwrap();
    let mut ids = vec![input.metadata().artifact_id()];
    let single = recovery_statements(&store, &lease).await;
    for i in 0..=RECOVERY_PAGE {
        let name = format!("output_{i}");
        let id = invocation(&lease, &name);
        let output = node_output(&input, id, "value");
        store.stage_artifact(&output).await.unwrap();
        store
            .commit(
                &lease,
                transition(
                    &name,
                    vec![node(id, success_payload(&output)), write(&output)],
                ),
            )
            .await
            .unwrap();
        ids.push(output.metadata().artifact_id());
        if ids.len() == RECOVERY_PAGE {
            assert_eq!(recovery_statements(&store, &lease).await, single);
        }
    }
    // Crossing a page adds one ordered metadata read and one evidence read.
    assert_eq!(recovery_statements(&store, &lease).await, single + 2);
    let last = *ids.iter().max().unwrap();
    let wrong = htlk_executable::digest::hash_bytes(b"another metadata record");
    let mut checks = RecoveryChecks::default();
    checks.required.insert(last, wrong);
    assert_eq!(
        store
            .recover_artifacts(&lease, vec![], 1, None, checks)
            .await,
        Err(StoreError::Corrupt)
    );
    store
        .connection
        .call(move |db| {
            db.execute(
                "DELETE FROM artifact_producers WHERE artifact_id=?1",
                [last.to_string()],
            )
        })
        .await
        .unwrap();
    assert_eq!(
        store.verify_artifacts(&lease, vec![], 1).await,
        Err(StoreError::Corrupt)
    );
    store
        .recover_artifacts(&lease, vec![], 1, None, Default::default())
        .await
        .unwrap();
    store.verify_artifacts(&lease, ids, 1).await.unwrap();
}
