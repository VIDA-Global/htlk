use super::*;

#[test]
fn metadata_pages_have_a_byte_ceiling_and_denied_definitions_are_not_decoded() {
    actix::System::new().block_on(async {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        let admitted = graph(&store, "bounded.test").await;
        let id = RunId::new("bounded".into(), &Limits::default()).unwrap();
        let root = ScopeInstanceId::root(&id, &Limits::default()).unwrap();
        store
            .create_run(RunSeed {
                run_id: id.clone(),
                fingerprint: admitted.fingerprint(),
                root_scope: root,
                actor: "host".into(),
                causation: "start".into(),
                timestamp_ms: 0,
            })
            .await
            .unwrap();
        let lease = store.acquire(&id, "owner".into(), 0, 1000).await.unwrap();
        let protection = SecurityLabels::new(vec!["x".repeat(250)], &Limits::default()).unwrap();
        store
            .commit(
                &lease,
                transition(
                    "records",
                    ["one", "two"]
                        .into_iter()
                        .map(|id| {
                            write(
                                RecordFamily::Observation,
                                id,
                                None,
                                object([(
                                    "influence_labels",
                                    protection.to_value(&Limits::default()).unwrap(),
                                )]),
                            )
                        })
                        .collect(),
                ),
            )
            .await
            .unwrap();
        let policy = Policy::all();
        let mut bounded = store.clone();
        bounded.config.limits.max_document_bytes = 900;
        let inspector = Inspector::new(bounded, policy.clone());
        let host = context("host", None);
        let snapshot = inspector
            .open_snapshot(&host, RunSelector::Id(id), None)
            .await
            .unwrap();
        pages(&inspector, &host, &snapshot).await;
        requests(&inspector, &host, &snapshot).await;
        hidden(&store, &host, &snapshot, &admitted, &policy).await;
    });
}

async fn pages(inspector: &Inspector, host: &InspectionContext, snapshot: &Snapshot) {
    assert_eq!(
        inspector
            .list_entities(
                host,
                snapshot,
                EntityKind::Records(RecordFamily::Observation),
                PageRequest::new(2)
            )
            .await
            .unwrap_err(),
        InspectionError::Limit
    );
    let first = inspector
        .list_entities(
            host,
            snapshot,
            EntityKind::Records(RecordFamily::Observation),
            PageRequest::new(1),
        )
        .await
        .unwrap();
    let cursor = first.next.unwrap();
    assert_eq!(first.items.len(), 1);
    let second = inspector
        .list_entities(
            host,
            snapshot,
            EntityKind::Records(RecordFamily::Observation),
            PageRequest {
                limit: 1,
                cursor: Some(cursor),
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_ne!(first.items[0].reference, second.items[0].reference);
}

async fn requests(inspector: &Inspector, host: &InspectionContext, snapshot: &Snapshot) {
    assert_eq!(
        inspector
            .inspect_entity(
                host,
                snapshot,
                &reference(snapshot, RecordFamily::Observation, "missing")
            )
            .await
            .unwrap_err(),
        InspectionError::Unknown
    );
    assert_eq!(
        inspector
            .list_entities(host, snapshot, EntityKind::Events, PageRequest::new(0))
            .await
            .unwrap_err(),
        InspectionError::InvalidRequest
    );
    assert_eq!(
        inspector
            .list_entities(host, snapshot, EntityKind::Events, PageRequest::new(4097))
            .await
            .unwrap_err(),
        InspectionError::InvalidRequest
    );
}

async fn hidden(
    store: &Store,
    host: &InspectionContext,
    snapshot: &Snapshot,
    admitted: &VerifiedExecutable<'_>,
    policy: &Arc<Policy>,
) {
    let inspector = Inspector::new(store.clone(), policy.clone());
    let graph = snapshot.reference_for(EntityId::Graph(admitted.fingerprint()));
    *policy.hidden.lock().unwrap() = Some(graph.entity.clone());
    store
        .connection
        .call(|db| db.execute_batch("UPDATE graphs SET envelope=x'00'"))
        .await
        .unwrap();
    assert_eq!(
        inspector
            .inspect_entity(host, snapshot, &graph)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    *policy.hidden.lock().unwrap() = None;
    assert_eq!(
        inspector
            .inspect_entity(host, snapshot, &graph)
            .await
            .unwrap_err(),
        InspectionError::Corrupt
    );
}

#[test]
fn structural_lifecycle_uses_only_the_selected_family_field_and_closed_states() {
    actix::System::new().block_on(async {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        let admitted = graph(&store, "lifecycle.fields").await;
        let run = run(&store, &admitted, "family-fields").await;
        let cases = lifecycle_cases();
        let writes = cases
            .iter()
            .map(|(family, id, payload, _)| write(*family, id, None, payload.clone()))
            .collect();
        store
            .commit(&run.lease, transition("lifecycle-fields", writes))
            .await
            .unwrap();
        let inspector = Inspector::new(store, Policy::all());
        let host = context("host", None);
        let snapshot = inspector
            .open_snapshot(&host, RunSelector::Id(run.id), None)
            .await
            .unwrap();
        for (family, id, _, expected) in cases {
            let inspection = inspector
                .inspect_entity(&host, &snapshot, &reference(&snapshot, family, id))
                .await
                .unwrap();
            assert_eq!(inspection.status, expected);
            assert!(!format!("{inspection:?}").contains("private-stage"));
            assert!(!format!("{inspection:?}").contains("private-state"));
        }
    });
}

type Case = (RecordFamily, &'static str, Value, Option<&'static str>);

fn lifecycle_cases() -> Vec<Case> {
    vec![
        (
            RecordFamily::Attempt,
            "prepared",
            object([
                ("dispatch_state", text("prepared")),
                ("status", text("active")),
                ("state", text("response_recorded")),
            ]),
            Some("prepared"),
        ),
        (
            RecordFamily::Attempt,
            "wrong-field",
            object([("state", text("prepared"))]),
            None,
        ),
        (
            RecordFamily::Attempt,
            "unknown",
            object([
                ("dispatch_state", text("private-stage")),
                ("status", text("prepared")),
            ]),
            None,
        ),
        (
            RecordFamily::Wait,
            "accepted",
            object([
                ("state", text("accepted")),
                ("status", text("active")),
                ("expires_at", Value::Integer(100)),
            ]),
            Some("accepted"),
        ),
        (
            RecordFamily::Wait,
            "unknown",
            object([
                ("state", text("private-state")),
                ("status", text("accepted")),
            ]),
            None,
        ),
        (
            RecordFamily::Observation,
            "wrong-family",
            object([("dispatch_state", text("prepared"))]),
            None,
        ),
    ]
}
