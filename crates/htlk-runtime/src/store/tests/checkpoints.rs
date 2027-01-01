use super::*;

#[actix::test]
async fn bounded_projection_preserves_both_label_families_without_disclosing_other_fields() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("protected");
    store.create_run(run.clone()).await.unwrap();
    let id = &run.run_id;
    let lease = store.acquire(id, "writer".into(), 1, 100).await.unwrap();
    let mut writes = vec![];
    for (key, label) in [("influence_labels", "cause"), ("security_labels", "secret")] {
        let mut record = write(key, None, true, 0);
        record.payload = Value::Map(
            cbor::Map::try_from_entries([
                (key.into(), Value::Array(vec![Value::Text(label.into())])),
                ("visible".into(), Value::Bool(true)),
                ("private".into(), Value::Text("hidden".into())),
            ])
            .unwrap(),
        );
        writes.push(record);
    }
    store
        .commit(&lease, transition("protected", writes, 2))
        .await
        .unwrap();
    let family = RecordFamily::Observation;
    let projected = store
        .inspection_records(id, family, &["visible"; 32])
        .await
        .unwrap();
    assert_eq!(projected.len(), 2);
    for (item, label) in projected.iter().zip(["cause", "secret"]) {
        let Value::Map(fields) = &item.payload else {
            panic!()
        };
        assert_eq!(fields.get("visible"), Some(&Value::Bool(true)));
        assert_eq!(fields.get("private"), None);
        assert_eq!(
            fields.get(&item.key.id),
            Some(&Value::Array(vec![Value::Text(label.into())]))
        );
    }
    assert_eq!(
        store.record_protection(id).await.unwrap().as_slice(),
        ["cause", "secret"]
    );
}

#[actix::test]
async fn scheduling_pages_skip_final_rows_without_hiding_history_or_later_blockers() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("live");
    store.create_run(run.clone()).await.unwrap();
    let id = &run.run_id;
    let lease = store.acquire(id, "writer".into(), 1, 100).await.unwrap();
    let mut writes = vec![];
    for family in [RecordFamily::Wait, RecordFamily::Invocation] {
        for name in ["a", "b", "c", "d"] {
            let mut record = write(name, None, matches!(name, "a" | "c"), 0);
            record.key.family = family;
            if family == RecordFamily::Wait {
                let state = if record.final_record {
                    "expired"
                } else {
                    "open"
                };
                record.payload = Value::Map(
                    cbor::Map::try_from_entries([("state".into(), Value::Text(state.into()))])
                        .unwrap(),
                );
            }
            writes.push(record);
        }
    }
    store
        .commit(&lease, transition("mixed", writes, 2))
        .await
        .unwrap();
    for family in [RecordFamily::Wait, RecordFamily::Invocation] {
        let all = store.records(id, family, None, 4).await.unwrap();
        assert_eq!(all.len(), 4);
        let mut reader = store.clone();
        reader.config.max_page_size = 1;
        let live = reader.unfinished(id, family).await.unwrap();
        assert_eq!(live, [all[1].clone(), all[3].clone()]);
    }
}

#[actix::test]
async fn checkpoint_pages_accept_the_last_encoded_byte_including_the_cursor() {
    let mut store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let id = populate(&store, "exact").await;
    // Each 300-byte byte string has a three-byte CBOR header and a one-byte ID.
    for (maximum, count) in [(607, 1), (608, 2)] {
        store.config.limits.max_document_bytes = maximum;
        let page = store
            .records(&id, RecordFamily::Invocation, None, 3)
            .await
            .unwrap();
        assert_eq!(page.len(), count);
    }
    store.config.limits.max_document_bytes = 513;
    let last = store
        .records(&id, RecordFamily::Invocation, Some("b"), 1)
        .await
        .unwrap();
    assert_eq!(last[0].payload, Value::Bytes(vec![1; 509]));
}

#[actix::test]
async fn duplicate_checkpoint_rows_cannot_be_returned_as_distinct_cursor_positions() {
    let store = SqliteStore::in_memory(StoreConfig::default())
        .await
        .unwrap();
    let run = populate(&store, "duplicates").await;
    // Simulate a corrupt checkpoint projection with two rows for the same head.
    store
        .connection
        .call(|db| {
            db.execute_batch(
                "CREATE TEMP VIEW records AS SELECT * FROM main.records
         UNION ALL SELECT * FROM main.records WHERE record_id='b'",
            )
        })
        .await
        .unwrap();
    let page = |after, count| store.records(&run, RecordFamily::Invocation, after, count);
    assert_eq!(page(None, 1).await.unwrap()[0].key.id, "a");
    assert_eq!(page(Some("a"), 2).await, Err(StoreError::Corrupt));
    assert_eq!(page(Some("b"), 1).await.unwrap()[0].key.id, "c");
}

#[actix::test]
async fn run_pages_count_each_utf8_identifier_and_its_separator_before_returning_any_row() {
    let store = SqliteStore::in_memory(StoreConfig::default())
        .await
        .unwrap();
    let first = populate(&store, "alpha").await;
    let second = populate(&store, "café").await;
    let mut reader = store.clone();
    reader.config.limits.max_document_bytes = 12;
    assert_eq!(
        reader.running_runs(None, 2).await.unwrap(),
        [first.clone(), second.clone()]
    );
    reader.config.limits.max_document_bytes = 11;
    assert_eq!(reader.running_runs(None, 2).await, Err(StoreError::Invalid));
    assert_eq!(
        reader.running_runs(None, 1).await.unwrap(),
        std::slice::from_ref(&first)
    );
    assert_eq!(
        reader.running_runs(Some(&first), 2).await.unwrap(),
        [second]
    );
}

async fn populate(store: &SqliteStore, name: &str) -> RunId {
    let run = seed(name);
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "writer".into(), 1, 100)
        .await
        .unwrap();
    let mut writes = vec![write("observation", None, false, 1)];
    for (id, size) in [("a", 300), ("b", 300), ("c", 509)] {
        let mut record = write(id, None, false, 0);
        record.key.family = RecordFamily::Invocation;
        record.payload = Value::Bytes(vec![1; size]);
        writes.push(record);
    }
    store
        .commit(&lease, transition("populate", writes, 2))
        .await
        .unwrap();
    run.run_id
}

#[actix::test]
async fn bounded_pages_continue_at_the_last_whole_record_and_groups_fall_back_to_point_reads() {
    let path = TempDb::new();
    let writer = SqliteStore::open(path.path(), StoreConfig::default())
        .await
        .unwrap();
    let run = populate(&writer, "first").await;
    let mut config = StoreConfig {
        max_page_size: 2,
        ..Default::default()
    };
    config.limits.max_document_bytes = 512;
    let reader = SqliteStore::open(path.path(), config).await.unwrap();
    let page = |after, n| reader.records(&run, RecordFamily::Invocation, after, n);
    for n in [0, 3] {
        assert_eq!(page(None, n).await, Err(StoreError::Invalid));
        assert_eq!(reader.running_runs(None, n).await, Err(StoreError::Invalid));
    }
    let first = page(None, 2).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].key.id, "a");
    let next = page(Some("a"), 2).await.unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].key.id, "b");
    assert_eq!(page(Some("b"), 2).await, Err(StoreError::Invalid));
    for ids in [vec!["a".into()], vec!["a".into(), "b".into(), "c".into()]] {
        assert_eq!(
            reader.invocation_group(&run, ids).await,
            Err(StoreError::Invalid)
        );
    }
    let ids = vec!["a".into(), "b".into()];
    assert_eq!(reader.invocation_group(&run, ids).await.unwrap(), None);
    for record in first.into_iter().chain(next) {
        assert_eq!(reader.record(&run, &record.key).await.unwrap(), record);
    }
    assert_eq!(
        reader
            .inspection_records(&run, RecordFamily::Observation, &["field"; 33])
            .await,
        Err(StoreError::Invalid)
    );
    assert_eq!(
        reader
            .inspection_records(&run, RecordFamily::Observation, &["field"])
            .await,
        Err(StoreError::Corrupt)
    );
}

#[actix::test]
async fn run_cursors_are_exclusive_and_unscoped_lookups_reject_ambiguous_records() {
    let store = SqliteStore::in_memory(StoreConfig::default())
        .await
        .unwrap();
    let second = populate(&store, "second").await;
    let first = populate(&store, "first").await;
    assert_eq!(
        store.running_runs(None, 1).await.unwrap(),
        std::slice::from_ref(&first)
    );
    assert_eq!(store.running_runs(Some(&first), 1).await.unwrap(), [second]);
    assert_eq!(
        store
            .find_record(RecordFamily::Observation, "observation")
            .await,
        Err(StoreError::Corrupt)
    );
    assert_eq!(
        store.record_protection(&first).await.unwrap(),
        crate::records::SecurityLabels::default()
    );
    store
        .connection
        .call(|db| {
            db.execute_batch(
                "PRAGMA ignore_check_constraints=ON;
        UPDATE record_heads SET revision=0 WHERE record_id='a'",
            )
        })
        .await
        .unwrap();
    let group = |a: &str, b: &str| store.invocation_group(&first, vec![a.into(), b.into()]);
    assert_eq!(group("b", "c").await.unwrap().unwrap().len(), 2);
    assert_eq!(group("a", "b").await, Err(StoreError::Corrupt));
}
