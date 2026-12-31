use super::*;

pub(super) async fn public_contract(store: &Store) {
    let admitted = graph(store, "inspection.test").await;
    let first = run(store, &admitted, "active-self").await;
    let second = run(store, &admitted, "active-other").await;
    let policy = Policy::all();
    let inspector = Inspector::new(store.clone(), policy.clone());
    let host = context("host", None);
    let caller = context("self", Some(first.id.clone()));
    let old = inspector
        .open_snapshot(&caller, RunSelector::Caller, None)
        .await
        .unwrap();
    discovery(&inspector, &host, &caller, &first, &second, &old).await;
    let selected = reference(&old, RecordFamily::Observation, "mcp-recorded");
    let (original, event) = history(&inspector, &host, &old, &selected).await;
    let (cursor_a, cursor_b) =
        check_projection(&inspector, &host, &old, &first, &selected, &policy).await;
    finish(store, &first.lease).await;
    let latest = inspector.refresh_snapshot(&caller, &old).await.unwrap();
    refresh(&inspector, &host, &old, &latest, &selected, original).await;
    terminal_runs(&inspector, &host, &caller, &first, &second).await;
    let next_a = inspector
        .read_changes(&host, Some(&cursor_a), None, 256)
        .await
        .unwrap();
    let next_b = inspector
        .read_changes(&host, Some(&cursor_b), None, 256)
        .await
        .unwrap();
    assert_eq!(next_a.next, next_b.next);
    assert!(!next_a.items.is_empty());
    for item in &next_a.items {
        let (_, entity) = inspector
            .resolve_reference(&host, &item.reference)
            .await
            .unwrap();
        assert_eq!(entity.reference.position_number(), item.position.number());
    }
    permissions(&inspector, &host, &old, &selected, &policy, &event).await;
    hidden(&inspector, &host, &old, &selected, &policy).await;
    // Inspection dispatches nothing: no header sequence changed after all reads.
    assert_eq!(
        store.run_header(&first.id).await.unwrap().sequence,
        latest.stored.header().sequence
    );
    assert_eq!(
        store.run_header(&second.id).await.unwrap().sequence,
        old.stored.header().sequence
    );
}

async fn check_projection(
    inspector: &Inspector,
    host: &InspectionContext,
    old: &Snapshot,
    first: &Run,
    selected: &Reference,
    policy: &Policy,
) -> (ChangeCursor, ChangeCursor) {
    let feed_a = inspector
        .read_changes(host, None, Some(old.position()), 256)
        .await
        .unwrap();
    let feed_b = inspector
        .read_changes(host, None, Some(old.position()), 256)
        .await
        .unwrap();
    assert_eq!(feed_a.next, feed_b.next);
    let projected = async || {
        inspector
            .read_record_changes(
                host,
                (&first.id, RecordFamily::Observation),
                None,
                Some(old.position()),
                256,
            )
            .await
            .unwrap()
    };
    let observations = projected().await;
    assert_eq!(observations.next, feed_a.next);
    assert!(!observations.items.is_empty());
    assert!(
        observations
            .items
            .iter()
            .all(|item| item.reference.run_id() == &first.id
                && item.reference.entity() == selected.entity())
    );
    policy.structure.store(false, Ordering::SeqCst);
    let denied = projected().await;
    assert_eq!(denied.next, feed_a.next);
    assert!(denied.items.is_empty());
    policy.structure.store(true, Ordering::SeqCst);
    assert_eq!(feed_a.items.len(), feed_b.items.len());
    (feed_a.next, feed_b.next)
}

async fn finish(store: &Store, lease: &RunLease) {
    let mut finish = transition(
        "finish",
        vec![write(
            RecordFamily::Observation,
            "mcp-recorded",
            Some(1),
            text("new-secret"),
        )],
    );
    finish.next_status = Some(RunStatus::Succeeded);
    store.commit(lease, finish).await.unwrap();
}

async fn discovery(
    inspector: &Inspector,
    host: &InspectionContext,
    caller: &InspectionContext,
    first: &Run,
    second: &Run,
    old: &Snapshot,
) {
    assert_eq!(old.run_id(), &first.id);
    assert_eq!(
        inspector
            .open_snapshot(&context("self", None), RunSelector::Caller, None)
            .await
            .unwrap_err(),
        InspectionError::InvalidRequest
    );
    assert_eq!(
        inspector
            .open_snapshot(caller, RunSelector::Id(second.id.clone()), None)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    let visible = inspector
        .list_runs(
            caller,
            InspectionRunFilter::default(),
            PageRequest::new(256),
        )
        .await
        .unwrap();
    assert_eq!(visible.items.len(), 1);
    assert_eq!(visible.items[0].reference.run_id(), &first.id);
    assert_eq!(
        inspector
            .list_runs(host, InspectionRunFilter::default(), PageRequest::new(256))
            .await
            .unwrap()
            .items
            .len(),
        2
    );
}

async fn history(
    inspector: &Inspector,
    host: &InspectionContext,
    old: &Snapshot,
    selected: &Reference,
) -> (Value, Reference) {
    let protected = inspector.inspect_entity(host, old, selected).await.unwrap();
    assert_eq!(protected.protection.labels, labels());
    assert!(!format!("{protected:?}").contains("response-secret"));
    let original = payload(
        inspector
            .read_content(host, old, selected, ContentKind::Payload, 65536)
            .await
            .unwrap(),
    );
    let history = inspector
        .read_history(host, old, Some(selected), PageRequest::new(256))
        .await
        .unwrap();
    assert_eq!(history.items.len(), 1);
    assert!(!format!("{history:?}").contains("response-secret"));
    let raw_event = inspector
        .read_content(
            host,
            old,
            &history.items[0].reference,
            ContentKind::Payload,
            65536,
        )
        .await
        .unwrap();
    assert!(format!("{raw_event:?}").contains("response-secret"));
    (original, history.items[0].reference.clone())
}

async fn refresh(
    inspector: &Inspector,
    host: &InspectionContext,
    old: &Snapshot,
    latest: &Snapshot,
    selected: &Reference,
    original: Value,
) {
    assert_ne!(old.position(), latest.position());
    assert_eq!(
        payload(
            inspector
                .read_content(host, old, selected, ContentKind::Payload, 65536)
                .await
                .unwrap()
        ),
        original
    );
    let refreshed = reference(latest, RecordFamily::Observation, "mcp-recorded");
    assert_eq!(
        payload(
            inspector
                .read_content(host, latest, &refreshed, ContentKind::Payload, 65536)
                .await
                .unwrap()
        ),
        text("new-secret")
    );
    assert_eq!(
        inspector
            .inspect_entity(host, latest, selected)
            .await
            .unwrap_err(),
        InspectionError::InvalidReference
    );
    assert_eq!(
        inspector
            .read_history(host, old, Some(selected), PageRequest::new(256))
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        inspector
            .read_history(host, latest, Some(&refreshed), PageRequest::new(256))
            .await
            .unwrap()
            .items
            .len(),
        2
    );
}

async fn terminal_runs(
    inspector: &Inspector,
    host: &InspectionContext,
    caller: &InspectionContext,
    first: &Run,
    second: &Run,
) {
    for viewer in [host, caller] {
        let terminal = inspector
            .list_runs(
                viewer,
                InspectionRunFilter {
                    status: Some(RunStatus::Succeeded),
                    ..Default::default()
                },
                PageRequest::new(256),
            )
            .await
            .unwrap();
        assert_eq!(terminal.items.len(), 1);
        assert_eq!(terminal.items[0].reference.run_id(), &first.id);
    }
    // A different caller may inspect the same active or terminal run with grants.
    assert!(
        inspector
            .open_snapshot(host, RunSelector::Id(first.id.clone()), None)
            .await
            .is_ok()
    );
    assert!(
        inspector
            .open_snapshot(host, RunSelector::Id(second.id.clone()), None)
            .await
            .is_ok()
    );
}

async fn permissions(
    inspector: &Inspector,
    host: &InspectionContext,
    old: &Snapshot,
    selected: &Reference,
    policy: &Policy,
    event: &Reference,
) {
    // Current discovery/structure/content are independent on every call/page.
    policy.content.store(false, Ordering::SeqCst);
    assert!(inspector.inspect_entity(host, old, selected).await.is_ok());
    assert_eq!(
        inspector
            .read_content(host, old, selected, ContentKind::Payload, 65536)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    assert_eq!(
        inspector
            .read_content(host, old, event, ContentKind::Payload, 65536)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    policy.structure.store(false, Ordering::SeqCst);
    policy.content.store(true, Ordering::SeqCst);
    assert_eq!(
        inspector
            .inspect_entity(host, old, selected)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    assert!(
        inspector
            .read_content(host, old, selected, ContentKind::Payload, 65536)
            .await
            .is_ok()
    );
    assert!(
        inspector
            .list_entities(
                host,
                old,
                EntityKind::Records(RecordFamily::Observation),
                PageRequest::new(1)
            )
            .await
            .unwrap()
            .items
            .is_empty()
    );
    policy.structure.store(true, Ordering::SeqCst);
}

async fn hidden(
    inspector: &Inspector,
    host: &InspectionContext,
    old: &Snapshot,
    selected: &Reference,
    policy: &Policy,
) {
    *policy.hidden.lock().unwrap() = Some(selected.entity.clone());
    assert_eq!(
        inspector
            .resolve_reference(host, selected)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    let hidden = inspector
        .list_entities(
            host,
            old,
            EntityKind::Records(RecordFamily::Observation),
            PageRequest::new(1),
        )
        .await
        .unwrap();
    assert!(hidden.items.is_empty());
    assert!(hidden.next.is_some());
    assert_eq!(
        inspector
            .read_content(host, old, selected, ContentKind::Payload, 65536)
            .await
            .unwrap_err(),
        InspectionError::Denied
    );
    *policy.hidden.lock().unwrap() = None;
    policy.discover.store(false, Ordering::SeqCst);
    assert!(
        inspector
            .list_runs(host, InspectionRunFilter::default(), PageRequest::new(1))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        inspector.refresh_snapshot(host, old).await.unwrap_err(),
        InspectionError::Denied
    );
    assert!(
        inspector
            .read_changes(host, None, None, 256)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    policy.discover.store(true, Ordering::SeqCst);
    assert!(matches!(
        inspector
            .read_content(host, old, selected, ContentKind::Payload, 1)
            .await
            .unwrap(),
        ContentResult::Unavailable(UnavailableReason::TooLarge)
    ));
}
