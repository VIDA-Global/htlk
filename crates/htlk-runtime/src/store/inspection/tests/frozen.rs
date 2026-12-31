use super::*;

// Same observable contract on both drivers, including arbitrary UTF-8 identities.
pub(super) async fn frozen_contract(store: &Store) {
    let empty = store.inspection_position().await.unwrap();
    assert_eq!(empty.number(), 0);
    let run = seed(&format!("run\0é{}", "x".repeat(8192)));
    store.create_run(run.clone()).await.unwrap();
    let creation = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    assert_eq!(creation.header().sequence, 1);
    assert_eq!(
        store
            .open_inspection_snapshot(&run.run_id, Some(&empty))
            .await,
        Err(StoreError::Missing)
    );
    let lease = store
        .acquire(&run.run_id, "owner\0é".into(), 0, 100)
        .await
        .unwrap();
    let initial = transition(
        "initial",
        vec![write("a\0é", None, 1), write("b", None, 2)],
        1,
    );
    store.commit(&lease, initial.clone()).await.unwrap();
    // These two one-byte checkpoints each have live and historical references.
    assert_eq!(store.checkpoint_payload_bytes().await.unwrap(), (2, 4));
    let frozen = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    let first_page = store
        .inspection_record_page(&frozen, RecordFamily::Observation, 0, 1)
        .await
        .unwrap();
    assert_eq!(first_page.len(), 1);
    assert_eq!(first_page[0].record.payload, Value::Integer(1));
    let old_changes = store
        .inspection_changes(0, Some(frozen.position()), 100)
        .await
        .unwrap();
    // Idempotent retries cannot invent a new commit or feed notice.
    store.commit(&lease, initial).await.unwrap();
    assert_eq!(
        store.inspection_position().await.unwrap(),
        *frozen.position()
    );
    assert_eq!(
        store.inspection_changes(0, None, 100).await.unwrap(),
        old_changes
    );
    let terminal = finish(store, &run, &lease, &frozen).await;
    check_records(store, &frozen, &first_page).await;
    check_feed(store, &frozen, &terminal, old_changes).await;
    check_filter(store, &frozen).await;
    check_bounds(store, &frozen).await;
}

async fn finish(
    store: &Store,
    run: &RunSeed,
    lease: &RunLease,
    frozen: &InspectionSnapshot,
) -> InspectionSnapshot {
    let mut finish = transition(
        "finish",
        vec![write("a\0é", Some(1), 99), write("c", None, 3)],
        2,
    );
    finish.next_status = Some(RunStatus::Succeeded);
    finish.root = Some(RootReplacement {
        fingerprint: Digest::from_bytes([2; 32]),
        root_scope: ScopeInstanceId::extended_root(&run.run_id, 1, &Limits::default()).unwrap(),
    });
    store.commit(lease, finish).await.unwrap();
    let terminal = store
        .open_inspection_snapshot(&run.run_id, None)
        .await
        .unwrap();
    assert_eq!(terminal.header().status, RunStatus::Succeeded);
    assert_eq!(frozen.header().status, RunStatus::Running);
    assert_ne!(terminal.header().root_scope, frozen.header().root_scope);
    assert_eq!(
        store
            .open_inspection_snapshot(&run.run_id, Some(frozen.position()))
            .await
            .unwrap(),
        *frozen
    );
    assert_eq!(
        store
            .inspection_record(frozen, &write("a\0é", None, 0).key)
            .await
            .unwrap()
            .payload,
        Value::Integer(1)
    );
    assert_eq!(
        store
            .inspection_record(&terminal, &write("a\0é", None, 0).key)
            .await
            .unwrap()
            .payload,
        Value::Integer(99)
    );
    assert_eq!(
        store
            .inspection_record(frozen, &write("c", None, 0).key)
            .await,
        Err(StoreError::Missing)
    );
    terminal
}

async fn check_records(
    store: &Store,
    frozen: &InspectionSnapshot,
    first_page: &[HistoricalRecord],
) {
    let rest = store
        .inspection_record_page(frozen, RecordFamily::Observation, first_page[0].cursor, 100)
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].record.key.id, "b");
    for row in [rest.first().unwrap(), &first_page[0]] {
        let exact = store
            .inspection_record_with_cursor(frozen, &row.record.key)
            .await
            .unwrap();
        assert_eq!(&exact, row);
    }
    assert_eq!(
        store
            .inspection_record_with_cursor(frozen, &write("c", None, 0).key)
            .await,
        Err(StoreError::Missing)
    );
    assert!(
        store
            .inspection_record_page(frozen, RecordFamily::Observation, rest[0].cursor, 100)
            .await
            .unwrap()
            .is_empty()
    );
    // Independent reconstruction from retained journal facts is the oracle.
    let history = store.inspection_journal(frozen, 0, 100).await.unwrap();
    assert_eq!(history.len(), frozen.header().sequence as usize);
    let mut replay = ReplayState::begin(&history[0], &Limits::default()).unwrap();
    for entry in &history[1..] {
        replay.apply(entry, &Limits::default()).unwrap();
    }
    assert_eq!(replay.header(), frozen.header());
    assert_eq!(
        replay.record(&first_page[0].record.key).unwrap(),
        &first_page[0].record
    );
    assert!(
        store
            .inspection_journal(frozen, frozen.header().sequence, 1)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn check_feed(
    store: &Store,
    frozen: &InspectionSnapshot,
    terminal: &InspectionSnapshot,
    old_changes: Vec<InspectionChange>,
) {
    for notice in store.pending_outbox(100).await.unwrap() {
        store.acknowledge(&notice).await.unwrap();
    }
    assert!(store.pending_outbox(100).await.unwrap().is_empty());
    assert_eq!(
        store
            .inspection_changes(0, Some(frozen.position()), 100)
            .await
            .unwrap(),
        old_changes
    );
    let mut consumer_a = Vec::new();
    let mut after = 0;
    loop {
        let page = store
            .inspection_changes(after, Some(terminal.position()), 1)
            .await
            .unwrap();
        if page.is_empty() {
            break;
        }
        assert_eq!(page.len(), 1);
        assert!(page[0].cursor > after);
        after = page[0].cursor;
        consumer_a.extend(page);
    }
    let consumer_b = store
        .inspection_changes(0, Some(terminal.position()), 100)
        .await
        .unwrap();
    assert_eq!(consumer_a, consumer_b);
    let last = consumer_b.last().unwrap();
    assert_eq!(last.position, *terminal.position());
    assert_eq!(last.sequence, terminal.header().sequence);
    assert!(
        consumer_b
            .iter()
            .any(|change| change.key.as_ref().is_some_and(|key| key.id == "a\0é"))
    );
    assert!(
        store
            .inspection_changes(last.cursor, Some(frozen.position()), 100)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn check_filter(store: &Store, frozen: &InspectionSnapshot) {
    // Candidate bounds, rather than an unbounded search for matching headers.
    let second = seed("second");
    store.create_run(second.clone()).await.unwrap();
    let filter = InspectionRunFilter {
        status: Some(RunStatus::Running),
        ..Default::default()
    };
    let page = store
        .inspection_runs(None, filter.clone(), 0, 1)
        .await
        .unwrap();
    assert!(page.runs.is_empty());
    let next = page.next.expect("filtered empty page still advances");
    let page2 = store
        .inspection_runs(Some(&page.position), filter, next, 1)
        .await
        .unwrap();
    assert_eq!(page2.runs[0].run_id, second.run_id);
    let historical_runs = store
        .inspection_runs(
            Some(frozen.position()),
            InspectionRunFilter::default(),
            0,
            100,
        )
        .await
        .unwrap();
    assert_eq!(historical_runs.runs, vec![frozen.header().clone()]);
    assert!(
        store
            .inspection_runs(
                Some(frozen.position()),
                InspectionRunFilter::default(),
                next,
                100
            )
            .await
            .unwrap()
            .runs
            .is_empty()
    );
}

async fn check_bounds(store: &Store, frozen: &InspectionSnapshot) {
    assert_eq!(
        store.inspection_position_at(-1).await,
        Err(StoreError::Invalid)
    );
    assert_eq!(
        store.inspection_position_at(i64::MAX).await,
        Err(StoreError::Invalid)
    );
    assert_eq!(
        store
            .inspection_record_page(frozen, RecordFamily::Observation, -1, 1)
            .await,
        Err(StoreError::Invalid)
    );
    assert_eq!(
        store
            .inspection_record_page(frozen, RecordFamily::Observation, 0, 0)
            .await,
        Err(StoreError::Invalid)
    );
    assert_eq!(
        store
            .inspection_changes(0, None, store.config.max_page_size + 1)
            .await,
        Err(StoreError::Invalid)
    );
}
