use super::*;

#[actix::test]
async fn malformed_journal_writes_do_not_become_unprotected_history() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let graph = graph(&store, "history").await;
    let run = run(&store, &graph, "history-shapes").await;
    let inspector = Inspector::new(store.clone(), Policy::all());
    let snapshot = inspector
        .open_snapshot(
            &context("host", None),
            RunSelector::Id(run.id.clone()),
            None,
        )
        .await
        .unwrap();
    let event = store
        .journal(&run.id, 0, 256)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.event == JournalEvent::RecordsCommitted)
        .unwrap();
    inspector
        .selected_event(&snapshot, event.clone())
        .await
        .unwrap();
    let writes = |fields| Value::Array(vec![Value::Array(vec![Value::Array(fields)])]);
    for body in [
        Value::Null,
        Value::Array(vec![]),
        writes(vec![Value::Null; 4]),
        writes(vec![Value::Null; 5]),
        writes(vec![Value::Null; 6]),
    ] {
        let mut changed = event.clone();
        let Value::Array(payload) = &mut changed.payload else {
            panic!()
        };
        payload[2] = body;
        assert!(matches!(
            inspector.selected_event(&snapshot, changed).await,
            Err(InspectionError::Corrupt)
        ));
    }
    inspector.selected_event(&snapshot, event).await.unwrap();
}

pub(super) fn failures(run: &Run) -> Value {
    let cause = object([("invocation_id", text(run.work))]);
    let absent = object([("edge", text("absent"))]);
    let causes = Value::Array(vec![cause.clone(), absent, cause]);
    Value::Array(vec![object([("causes", causes)])])
}

pub(super) async fn check(
    inspector: &Inspector,
    host: &InspectionContext,
    old: &Snapshot,
    run: &Run,
    repeat: InvocationId,
    graph: &Reference,
) {
    let follow = async |source: &Reference, relation| {
        inspector
            .follow_relations(host, old, source, relation, PageRequest::new(256))
            .await
            .unwrap()
            .items
    };
    let root = reference(old, RecordFamily::Scope, run.root);
    let work = reference(old, RecordFamily::Invocation, run.work);
    let loop_node = reference(old, RecordFamily::Invocation, repeat);
    let children = follow(
        &old.reference_for(EntityId::Run),
        RelationKind::ExecutionChild,
    )
    .await;
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].target.entity(), root.entity());
    let origin = follow(&loop_node, RelationKind::OriginExecutable).await;
    assert_eq!(origin.len(), 1);
    assert_eq!(origin[0].target.entity(), graph.entity());
    assert_eq!(origin[0].target.position_number(), graph.position_number());
    let causes = follow(&loop_node, RelationKind::Causes).await;
    // Repeated coordinator causes collapse. Application data cannot supply links.
    assert_eq!(causes.len(), 1);
    assert_eq!(causes[0].target.entity(), work.entity());
    let wait = reference(old, RecordFamily::Wait, "wait-one");
    let attempt = reference(old, RecordFamily::Attempt, "attempt-one");
    let iteration = ScopeInstanceId::iteration(repeat, 0, &Limits::default()).unwrap();
    let child = reference(old, RecordFamily::Scope, iteration);
    for (source, expected) in [
        (&child, &loop_node),
        (&loop_node, &root),
        (&attempt, &work),
        (&wait, &work),
    ] {
        let parents = follow(source, RelationKind::ExecutionParent).await;
        assert_eq!(parents.len(), 1);
        assert_eq!(parents[0].target.entity(), expected.entity());
    }
    let nodes = follow(&root, RelationKind::ExecutionChild).await;
    assert_eq!(nodes.len(), 2);
    for expected in [&work, &loop_node] {
        assert!(
            nodes
                .iter()
                .any(|link| link.target.entity() == expected.entity())
        );
    }
    for (source, relation) in [
        (graph, RelationKind::Bindings),
        (&wait, RelationKind::Bindings),
        (&wait, RelationKind::WaitRequest),
        (&wait, RelationKind::OriginExecutable),
        (&wait, RelationKind::InstanceOf),
        (&loop_node, RelationKind::Produces),
        (&work, RelationKind::Produces),
        (&work, RelationKind::Causes),
        (&work, RelationKind::Provenance),
    ] {
        assert!(follow(source, relation).await.is_empty(), "{relation:?}");
    }
}
