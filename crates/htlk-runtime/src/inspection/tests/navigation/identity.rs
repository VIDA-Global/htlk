use super::*;

#[actix::test]
async fn only_the_loop_definition_links_to_its_reusable_body_even_before_execution() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let graph = graph(&store, "authored.body").await;
    let run = run(&store, &graph, "body").await;
    let inspector = Inspector::new(store, Policy::all());
    let host = context("host", None);
    let pin = inspector
        .open_snapshot(&host, RunSelector::Id(run.id), None)
        .await
        .unwrap();
    let executable = graph.fingerprint();
    let scope = graph.document().fields().root_scope;
    for name in ["work", "repeat"] {
        let source = pin.reference_for(EntityId::NodeDefinition {
            executable,
            scope,
            node: name.parse().unwrap(),
        });
        let page = inspector
            .follow_relations(
                &host,
                &pin,
                &source,
                RelationKind::DefinitionUse,
                PageRequest::new(10),
            )
            .await
            .unwrap();
        if name == "work" {
            assert!(page.items.is_empty());
        } else {
            let body = graph
                .document()
                .fields()
                .scopes
                .keys()
                .find(|id| **id != scope)
                .unwrap();
            assert_eq!(page.items.len(), 1);
            assert_eq!(
                page.items[0].target.entity(),
                &EntityId::ScopeDefinition { executable, scope: *body }
            );
        }
    }
}

fn alter(mut write: RecordWrite, field: &str, value: Value) -> RecordWrite {
    let Value::Map(entries) = write.payload else {
        panic!()
    };
    let changed = entries.iter().map(|(k, v)| {
        (
            k.to_owned(),
            if k == field {
                value.clone()
            } else {
                v.clone()
            },
        )
    });
    write.payload = Value::Map(Map::try_from_entries(changed).unwrap());
    write.expected_revision = Some(1);
    write
}

#[actix::test]
async fn malformed_instance_links_are_corrupt_only_at_the_affected_pin() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let graph = graph(&store, "instance.links").await;
    let inspector = Inspector::new(store.clone(), Policy::all());
    let host = context("host", None);
    let foreign = text(Digest::from_bytes([5; 32]));
    for (index, (field, value)) in [
        ("origin_executable", foreign.clone()),
        ("definition_digest", foreign),
        ("scope_use", Value::Array(vec![])),
        (
            "scope_use",
            Value::Array(vec![text("other"), text("scope"), text("work")]),
        ),
        (
            "scope_use",
            Value::Array(vec![text("node"), Value::Null, text("work")]),
        ),
        ("invocation_id", text("missing")),
    ]
    .into_iter()
    .enumerate()
    {
        let r = run(&store, &graph, &format!("damage{index}")).await;
        let pin = || inspector.open_snapshot(&host, RunSelector::Id(r.id.clone()), None);
        let old = pin().await.unwrap();
        let proposal = match field {
            "scope_use" => scope_write(&graph, r.root),
            "invocation_id" => write(
                RecordFamily::Observation,
                "mcp-recorded",
                None,
                object([("invocation_id", text(r.work))]),
            ),
            _ => invocation_write(&graph, r.root, r.work),
        };
        let entity = EntityId::Record(proposal.key.clone());
        let change = alter(proposal, field, value);
        store
            .commit(&r.lease, transition("change", vec![change]))
            .await
            .unwrap();
        let current = pin().await.unwrap();
        let result = inspector.select(&host, &current, entity.clone()).await;
        assert_eq!(result.unwrap_err(), InspectionError::Corrupt, "{field}");
        inspector.select(&host, &old, entity).await.unwrap();
    }
}
