use super::*;

async fn history() -> Vec<JournalEntry> {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("history");
    store.create_run(run.clone()).await.unwrap();
    let lease = store
        .acquire(&run.run_id, "worker".into(), 0, 100)
        .await
        .unwrap();
    let mut extension = transition("extend", vec![write("item", None, false, 1)], 1);
    extension.expected_fingerprint = Some(run.fingerprint);
    extension.root = Some(RootReplacement {
        fingerprint: Digest::from_bytes([2; 32]),
        root_scope: ScopeInstanceId::extended_root(&run.run_id, 1, &Limits::default()).unwrap(),
    });
    store.commit(&lease, extension).await.unwrap();
    let mut finish = transition("done", vec![write("item", Some(1), true, 2)], 2);
    finish.next_status = Some(RunStatus::Succeeded);
    store.commit(&lease, finish).await.unwrap();
    let events = store.journal(&run.run_id, 0, 8).await.unwrap();
    let replay = reconstruct(&events, &Limits::default()).unwrap();
    assert_eq!(
        replay.header(),
        &store.run_header(&run.run_id).await.unwrap()
    );
    assert_eq!(replay.header().fingerprint, Digest::from_bytes([2; 32]));
    events
}

fn reconstruct(events: &[JournalEntry], limits: &Limits) -> Result<ReplayState, StoreError> {
    let mut state = ReplayState::begin(&events[0], limits)?;
    for entry in &events[1..] {
        state.apply(entry, limits)?;
    }
    Ok(state)
}

fn reject(prefix: &[JournalEntry], entry: &JournalEntry) {
    let limits = &Limits::default();
    let mut state = reconstruct(prefix, limits).unwrap();
    assert_eq!(state.apply(entry, limits), Err(StoreError::Corrupt));
}

#[actix::test]
async fn parking_releases_authority_only_for_the_exact_owner_and_a_nonpast_wake() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let run = seed("parked");
    store.create_run(run.clone()).await.unwrap();
    let id = &run.run_id;
    let lease = store.acquire(id, "worker".into(), 10, 100).await.unwrap();
    store
        .park_run(&lease, 20, 2, 30, false)
        .await
        .unwrap()
        .unwrap();
    let events = store.journal(id, 0, 8).await.unwrap();
    let [created, claim, park] = events.as_slice() else {
        panic!("missing park receipt")
    };
    assert_eq!(park.event, JournalEvent::OwnershipParked);
    let limits = &Limits::default();
    let replay = reconstruct(&events, limits).unwrap();
    assert_eq!(replay.header(), &store.run_header(id).await.unwrap());
    assert!(replay.header().owner.is_none());
    for event in [claim, park] {
        let prefix = if event == claim {
            std::slice::from_ref(created)
        } else {
            &events[..2]
        };
        let mut changed = event.clone();
        changed.actor = "other".into();
        reject(prefix, &changed);
        let mut changed = event.clone();
        changed.command_id = Some("unrelated".into());
        reject(prefix, &changed);
    }
    let mut changed = park.clone();
    changed.causation = "command".into();
    reject(&events[..2], &changed);
    let mut immediate = park.clone();
    let Value::Array(fields) = &mut immediate.payload else {
        panic!()
    };
    fields[2] = Value::Integer(19);
    reject(&events[..2], &immediate);
    let Value::Array(fields) = &mut immediate.payload else {
        panic!()
    };
    fields[2] = Value::Integer(20);
    let mut state = reconstruct(&events[..2], limits).unwrap();
    state.apply(&immediate, limits).unwrap();
    assert_eq!(state.header(), replay.header());
}

#[actix::test]
async fn a_terminal_run_cannot_be_parked_renewed_or_changed_even_under_its_last_lease() {
    let events = history().await;
    for kind in [
        JournalEvent::OwnershipParked,
        JournalEvent::OwnershipRenewed,
        JournalEvent::RecordsCommitted,
    ] {
        let mut extra = if kind == JournalEvent::RecordsCommitted {
            let mut command = events[2].clone();
            command.command_id = Some("new".into());
            let Value::Array(wrapper) = &mut command.payload else {
                panic!()
            };
            wrapper[2] = Value::Array(vec![
                Value::Array(vec![]),
                Value::Null,
                Value::Null,
                Value::Null,
            ]);
            command
        } else {
            events[1].clone()
        };
        extra.event = kind;
        extra.timestamp_ms = 3;
        extra.sequence = 5;
        reject(&events, &extra);
    }
}

#[actix::test]
async fn each_successor_needs_a_fresh_command_and_the_current_record_revision() {
    let events = history().await;
    let mut duplicate = events[3].clone();
    duplicate.command_id = events[2].command_id.clone();
    reject(&events[..3], &duplicate);
    let mut stale = events[2].clone();
    stale.sequence = 4;
    stale.command_id = Some("insert-again".into());
    let Value::Array(wrapper) = &mut stale.payload else {
        panic!()
    };
    let Value::Array(body) = &mut wrapper[2] else {
        panic!()
    };
    body[2] = Value::Null;
    body[3] = Value::Null;
    reject(&events[..3], &stale);
    for payload in [
        Value::Null,
        Value::Array(vec![Value::Null, Value::Integer(1), Value::Integer(100)]),
        Value::Array(vec![
            Value::Text("worker".into()),
            Value::Null,
            Value::Integer(100),
        ]),
    ] {
        let mut bad = events[1].clone();
        bad.payload = payload;
        reject(&events[..1], &bad);
    }
}

#[actix::test]
async fn replay_bounds_retained_commands_even_when_each_event_fits() {
    let events = history().await;
    let limits = Limits {
        max_document_bytes: 512,
        ..Default::default()
    };
    for event in &events {
        cbor::encode(&event.payload, &limits).unwrap();
    }
    reconstruct(&events, &limits).unwrap();
    let mut state = reconstruct(&events[..3], &limits).unwrap();
    let mut last = events[3].clone();
    last.command_id = Some("x".repeat(400));
    assert_eq!(state.apply(&last, &limits), Err(StoreError::Invalid));
}
