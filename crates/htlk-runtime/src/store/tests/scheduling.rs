use super::*;

#[actix::test]
async fn only_a_future_park_at_the_released_sequence_can_suppress_discovery() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("park");
    let id = &run.run_id;
    store.create_run(run.clone()).await.unwrap();
    let lease = store.acquire(id, "worker".into(), 1, 100).await.unwrap();
    let initial = store.run_header(id).await.unwrap();
    assert_eq!(store.parked_deadline(id).await.unwrap(), None);
    for wake in [9, 10] {
        assert_eq!(
            store
                .park_run(&lease, 10, initial.sequence, wake, false)
                .await,
            Err(StoreError::Conflict)
        );
        assert_eq!(store.run_header(id).await.unwrap(), initial);
    }
    let released = store
        .park_run(&lease, 10, initial.sequence, 20, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(released, initial.sequence + 1);
    assert_eq!(store.parked_deadline(id).await.unwrap(), Some(20));
    assert!(!store.parked_at(id, initial.sequence, 19).await.unwrap());
    assert!(store.parked_at(id, released, 19).await.unwrap());
    assert!(!store.parked_at(id, released, 20).await.unwrap());
    let early = store.due_runs(19, 1, None, vec![]).await.unwrap();
    assert!(early.runs.is_empty());
    assert_eq!(early.next_eligible, Some(20));
    let due = store.due_runs(20, 1, None, vec![]).await.unwrap();
    assert_eq!(due.runs, std::slice::from_ref(id));
    let next = store.acquire(id, "next".into(), 20, 100).await.unwrap();
    assert_eq!(store.parked_deadline(id).await.unwrap(), None);
    let current = store.run_header(id).await.unwrap();
    let handed = store
        .park_run(&next, 21, current.sequence, 19, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(store.parked_deadline(id).await.unwrap(), Some(21));
    assert!(!store.parked_at(id, handed, 21).await.unwrap());
}

#[test]
fn due_pages_observe_byte_and_selection_bounds_without_losing_the_next_run() {
    actix::System::new().block_on(check_due_pages());
}

async fn check_due_pages() {
    let mut store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let mut ids = Vec::new();
    for prefix in ["a", "b", "c"] {
        let run = seed(&prefix.repeat(100));
        ids.push(run.run_id.clone());
        store.create_run(run).await.unwrap();
    }
    assert!(matches!(
        store.due_runs(0, 2, Some(ids.clone()), vec![]).await,
        Err(StoreError::Invalid)
    ));
    store.config.limits.max_document_bytes = 202;
    let page = store
        .due_runs(0, 3, Some(ids.clone()), vec![])
        .await
        .unwrap();
    assert_eq!(page.runs, ids[..2]);
    let rest = store.due_runs(0, 3, None, page.runs).await.unwrap();
    assert_eq!(rest.runs, ids[2..]);
    store.config.limits.max_document_bytes -= 1;
    assert_eq!(
        store.due_runs(0, 3, None, vec![]).await.unwrap().runs,
        ids[..1]
    );
    assert!(
        store
            .due_runs(0, 3, Some(vec![]), vec![])
            .await
            .unwrap()
            .runs
            .is_empty()
    );
}

#[test]
fn stale_parking_and_cached_deadlines_cannot_hide_a_new_checkpoint() {
    actix::System::new().block_on(check_checkpoint_visibility());
}

async fn check_checkpoint_visibility() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("sequence");
    let id = &run.run_id;
    store.create_run(run.clone()).await.unwrap();
    let lease = store.acquire(id, "worker".into(), 0, 100).await.unwrap();
    let (initial, _) = store.deadlines(id, 1, None).await.unwrap();
    assert!(initial.next.is_none());
    let mut checkpoint = write("run", None, false, 0);
    checkpoint.key.family = RecordFamily::Usage;
    checkpoint.payload = Value::Map(
        cbor::Map::try_from_entries([("deadline_ms".into(), Value::Integer(8))]).unwrap(),
    );
    let published = store
        .commit(&lease, transition("deadline", vec![checkpoint], 2))
        .await
        .unwrap();
    let before = counts(&store).await;
    assert_eq!(
        store.park_run(&lease, 3, initial.sequence, 20, false).await,
        Err(StoreError::Conflict)
    );
    assert_eq!(counts(&store).await, before);
    let (fresh, target) = store.deadlines(id, 7, Some(initial)).await.unwrap();
    assert_eq!((fresh.sequence, fresh.next), (published.sequence, Some(8)));
    assert!(target.is_none());
    assert!(matches!(
        store.deadlines(id, 8, Some(fresh)).await.unwrap().1,
        Some(DeadlineTarget::Run)
    ));
    let mut corrupt = write("run", Some(1), false, 0);
    corrupt.key.family = RecordFamily::Usage;
    store
        .commit(&lease, transition("corrupt", vec![corrupt], 4))
        .await
        .unwrap();
    assert!(matches!(
        store.deadlines(id, 7, Some(fresh)).await,
        Err(StoreError::Corrupt)
    ));
}
