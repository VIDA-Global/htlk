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

#[actix::test]
async fn node_projections_match_filtered_family_order_and_keep_all_selected_labels() {
    let mut store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("node-projection");
    let id = &run.run_id;
    store.create_run(run.clone()).await.unwrap();
    let lease = store.acquire(id, "writer".into(), 1, 100).await.unwrap();
    let names = [
        "s:%_:", "s:%_:é", "s:%_:a", "s:%_;", "s:ab:a", "s:%_0", "s:%_:\0",
    ];
    let mut writes = Vec::new();
    for name in names {
        for family in [
            RecordFamily::Guard,
            RecordFamily::Binding,
            RecordFamily::Response,
        ] {
            let mut entry = write(name, None, true, 0);
            entry.key.family = family;
            entry.payload = Value::Map(
                cbor::Map::try_from_entries([
                    (
                        "security_labels".into(),
                        Value::Array(vec![Value::Text("private".into())]),
                    ),
                    (
                        "influence_labels".into(),
                        Value::Array(vec![Value::Text("derived".into())]),
                    ),
                    ("state".into(), Value::Text(name.into())),
                    ("omitted".into(), Value::Null),
                ])
                .unwrap(),
            );
            writes.push(entry);
        }
    }
    store
        .commit(&lease, transition("projection", writes, 2))
        .await
        .unwrap();
    store.config.max_page_size = 1;
    for family in [RecordFamily::Guard, RecordFamily::Response] {
        compare_keys(&store, id, family).await;
    }
    let all = store
        .inspection_records(id, RecordFamily::Binding, &["state"])
        .await
        .unwrap();
    let expected = all
        .into_iter()
        .filter(|r| r.key.id.starts_with("s:%_:"))
        .collect::<Vec<_>>();
    let rows = store
        .inspection_bindings(id, "s:%_", &["state"])
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows, expected);
    assert_eq!(
        store.inspection_bindings(id, "s:%_", &["state"; 33]).await,
        Err(StoreError::Invalid)
    );
}

async fn compare_keys(store: &SqliteStore, id: &RunId, family: RecordFamily) {
    let keys = ["s:%_:é", "s:%_:", "missing", "s:ab:a", "s:%_:\0"]
        .map(String::from)
        .into();
    let all = store
        .inspection_records(id, family, &["state"])
        .await
        .unwrap();
    let rows = store
        .inspection_keys(id, family, &["state"], &keys)
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows,
        all.into_iter()
            .filter(|r| keys.contains(&r.key.id))
            .collect::<Vec<_>>()
    );
    assert!(
        store
            .inspection_keys(id, family, &[], &Default::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .inspection_keys(id, family, &["state"; 33], &keys)
            .await,
        Err(StoreError::Invalid)
    );
    let mut small = store.clone();
    small.config.limits.max_document_bytes = 110;
    assert_eq!(
        small.inspection_keys(id, family, &["state"], &keys).await,
        Err(StoreError::Invalid)
    );
    let one = [String::from("s:%_:é")].into();
    assert_eq!(
        small
            .inspection_keys(id, family, &["state"], &one)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[actix::test]
async fn node_projection_skips_unselected_values_but_fails_on_selected_corruption() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("project-damage");
    store.create_run(run.clone()).await.unwrap();
    let id = &run.run_id;
    let lease = store.acquire(id, "writer".into(), 1, 100).await.unwrap();
    let mut good = write("good", None, true, 0);
    good.payload = Value::Map(cbor::Map::try_from_entries([("ok".into(), Value::Null)]).unwrap());
    let bad = write("bad", None, true, 0);
    store
        .commit(&lease, transition("selected", vec![good, bad], 2))
        .await
        .unwrap();
    let family = RecordFamily::Observation;
    let keys = [String::from("good")].into();
    assert_eq!(
        store
            .inspection_keys(id, family, &["ok"], &keys)
            .await
            .unwrap()
            .len(),
        1
    );
    let bad = [String::from("bad")].into();
    assert_eq!(
        store.inspection_keys(id, family, &["ok"], &bad).await,
        Err(StoreError::Corrupt)
    );
    assert_eq!(
        store.inspection_records(id, family, &["ok"]).await,
        Err(StoreError::Corrupt)
    );
}
