use super::*;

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
