use super::*;

#[actix::test]
async fn pinned_headers_and_definitions_are_distinct_payloads_with_exact_encoded_limits() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let admitted = graph(&store, "payload.test").await;
    let run = run(&store, &admitted, "payload").await;
    let host = context("self", Some(run.id));
    let inspector = Inspector::new(store, Policy::all());
    let pin = inspector
        .open_snapshot(&host, RunSelector::Caller, None)
        .await
        .unwrap();
    let header = pin.reference();
    let graph = pin.reference_for(EntityId::Graph(admitted.fingerprint()));
    let read = async |reference: &Reference, kind, maximum| {
        inspector
            .read_content(&host, &pin, reference, kind, maximum)
            .await
    };
    for (kind, maximum) in [
        (ContentKind::Payload, 0),
        (ContentKind::Payload, 64 * 1024 * 1024 + 1),
        (ContentKind::ArtifactValue, 1024),
    ] {
        assert!(matches!(
            read(&header, kind, maximum).await,
            Err(InspectionError::InvalidRequest)
        ));
    }
    let ContentResult::Available(content) = read(&header, ContentKind::Payload, 1_048_576)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(content.value,ContentValue::Run(ref value) if value==pin.stored.header()));
    let ContentResult::Available(content) =
        read(&graph, ContentKind::Payload, 1_048_576).await.unwrap()
    else {
        panic!()
    };
    let ContentValue::Definition(definition) = content.value else {
        panic!()
    };
    let size = cbor::encode(&definition, &Limits::default()).unwrap().len();
    assert!(matches!(
        read(&graph, ContentKind::Payload, size - 1).await.unwrap(),
        ContentResult::Unavailable(UnavailableReason::TooLarge)
    ));
    assert!(matches!(
        read(&graph, ContentKind::Payload, size).await.unwrap(),
        ContentResult::Available(_)
    ));
}

#[actix::test]
async fn denied_history_advances_by_scanned_events_and_cannot_be_rebound_to_a_graph() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let admitted = graph(&store, "history.test").await;
    let run = run(&store, &admitted, "history").await;
    let host = context("self", Some(run.id));
    let policy = Policy::all();
    let inspector = Inspector::new(store, policy.clone());
    let snapshot = inspector
        .open_snapshot(&host, RunSelector::Caller, None)
        .await
        .unwrap();
    let graph = snapshot.reference_for(EntityId::Graph(admitted.fingerprint()));
    assert!(matches!(
        inspector
            .read_history(&host, &snapshot, Some(&graph), PageRequest::new(1))
            .await,
        Err(InspectionError::InvalidRequest)
    ));
    let page = async |cursor| {
        inspector
            .read_history(&host, &snapshot, None, PageRequest { limit: 1, cursor })
            .await
            .unwrap()
    };
    *policy.hidden.lock().unwrap() = Some(EntityId::Event(1));
    let first = page(None).await;
    assert!(first.items.is_empty() && first.next.is_some());
    policy.structure.store(false, Ordering::SeqCst);
    let second = page(first.next).await;
    assert!(second.items.is_empty() && second.next.is_some());
    policy.structure.store(true, Ordering::SeqCst);
    let third = page(second.next).await;
    assert_eq!(third.items.len(), 1);
    assert_eq!(third.items[0].sequence, 3);
}

#[actix::test]
async fn run_start_cursor_includes_creation_and_rechecks_run_visibility() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let admitted = graph(&store, "start.test").await;
    let host = context("host", None);
    let policy = Policy::all();
    let inspector = Inspector::new(store.clone(), policy.clone());
    for name in ["first", "second"] {
        let prefix = inspector
            .read_changes(&host, None, None, 256)
            .await
            .unwrap();
        let current = run(&store, &admitted, name).await;
        let pin = inspector
            .open_snapshot(&host, RunSelector::Id(current.id), None)
            .await
            .unwrap();
        let cursor = inspector.run_start_cursor(&host, &pin).await.unwrap();
        assert_eq!(cursor, prefix.next);
        let all = inspector
            .read_changes(&host, None, Some(pin.position()), 256)
            .await
            .unwrap();
        let tail = inspector
            .read_changes(&host, Some(&cursor), Some(pin.position()), 256)
            .await
            .unwrap();
        assert!(!tail.items.is_empty());
        assert_eq!(tail.next, all.next);
        let refs = |items: &[Change]| {
            items
                .iter()
                .map(|c| c.reference.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(refs(&tail.items), refs(&all.items[prefix.items.len()..]));
        policy.structure.store(false, Ordering::SeqCst);
        assert!(matches!(
            inspector.run_start_cursor(&host, &pin).await,
            Err(InspectionError::Denied)
        ));
        policy.structure.store(true, Ordering::SeqCst);
    }
}

#[actix::test]
async fn change_cursors_skip_denied_records_without_skipping_the_next_visible_record() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let admitted = graph(&store, "feed.test").await;
    run(&store, &admitted, "feed").await;
    let host = context("host", None);
    let policy = Policy::all();
    let inspector = Inspector::new(store, policy.clone());
    let baseline = inspector
        .read_changes(&host, None, None, 256)
        .await
        .unwrap();
    let read = async |cursor: Option<ChangeCursor>| {
        inspector
            .read_changes(&host, cursor.as_ref(), Some(&baseline.through), 1)
            .await
    };
    for after in [-1, 0] {
        let namespace = if after < 0 {
            baseline.next.namespace.clone()
        } else {
            "foreign".into()
        };
        assert!(matches!(
            read(Some(ChangeCursor { namespace, after })).await,
            Err(InspectionError::InvalidCursor)
        ));
    }
    policy.structure.store(false, Ordering::SeqCst);
    let first = read(None).await.unwrap();
    assert!(first.items.is_empty());
    assert_eq!(first.next.after, baseline.items[0].cursor);
    policy.structure.store(true, Ordering::SeqCst);
    let record = baseline
        .items
        .iter()
        .position(|c| matches!(c.reference.entity(), EntityId::Record(_)))
        .unwrap();
    let hidden = &baseline.items[record];
    *policy.hidden.lock().unwrap() = Some(hidden.reference.entity().clone());
    let mut cursor = first.next;
    cursor.after = baseline.items[record - 1].cursor;
    let denied = read(Some(cursor)).await.unwrap();
    assert!(denied.items.is_empty());
    assert_eq!(denied.next.after, hidden.cursor);
    *policy.hidden.lock().unwrap() = None;
    let resumed = read(Some(denied.next)).await.unwrap();
    assert_eq!(
        resumed.items[0].reference,
        baseline.items[record + 1].reference
    );
}

#[actix::test]
async fn repeated_inspection_reuses_only_an_unchanged_canonical_document() {
    let store = Store::in_memory(StoreConfig::default()).await.unwrap();
    let executable = graph(&store, "memo.test").await;
    let id = executable.fingerprint();
    let inspector = Inspector::new(store.clone(), Policy::all());
    let first = inspector.document(id).await.unwrap();
    let second = inspector.clone().document(id).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    // Same fingerprint, same history, different stored envelope.
    store
        .connection
        .call(|db| db.execute("UPDATE graphs SET envelope=x'00'", []))
        .await
        .unwrap();
    assert!(matches!(
        inspector.document(id).await,
        Err(InspectionError::Corrupt)
    ));
}
