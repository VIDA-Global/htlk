//! Rebuild every prefix independently: rejected entries invalidate the replay state.
use super::*;
use htlk::runtime::store::JournalEntry;

async fn journal() -> Vec<JournalEntry> {
    let f = Fixture::new(10000).await;
    let graph = f
        .compile(
            r#"ir_version="0.1" graph test.replay {
        inputs={} outputs={v=integer} nodes{n=eval(integer,1)}
        edges{edge value{from=n.outputs.value to=outputs.v}}
    }"#,
        )
        .await;
    let started = f
        .runtime
        .start_run(
            &context("alice"),
            graph.fingerprint,
            &inputs(&[]),
            "start",
            None,
        )
        .await
        .unwrap();
    let events = f.store.journal(&started.run_id, 0, 100).await.unwrap();
    let state = rebuild(&events);
    assert_eq!(
        state.header(),
        &f.store.run_header(&started.run_id).await.unwrap()
    );
    assert_eq!(state.start_receipt().unwrap().principal, "alice");
    events
}

fn rebuild(events: &[JournalEntry]) -> ReplayState {
    let limits = Limits::default();
    let mut state = ReplayState::begin(&events[0], &limits).unwrap();
    for event in &events[1..] {
        state.apply(event, &limits).unwrap();
    }
    state
}

fn reject(events: &[JournalEntry], index: usize, change: impl FnOnce(&mut JournalEntry)) {
    let mut altered = events[index].clone();
    change(&mut altered);
    let limits = Limits::default();
    if index == 0 {
        assert!(matches!(
            ReplayState::begin(&altered, &limits),
            Err(StoreError::Corrupt)
        ));
    } else {
        let mut state = rebuild(&events[..index]);
        assert_eq!(
            state.apply(&altered, &limits),
            Err(StoreError::Corrupt),
            "{altered:?}"
        );
    }
}

fn array(value: &mut Value) -> &mut Vec<Value> {
    let Value::Array(values) = value else {
        panic!("expected journal tuple")
    };
    values
}

#[actix::test]
async fn creation_and_initialization_are_versioned_unique_and_causally_ordered() {
    let events = journal().await;
    reject(&events, 0, |e| e.sequence = 2);
    reject(&events, 0, |e| e.event = JournalEvent::RunInitialized);
    reject(&events, 0, |e| e.record_version = "0.2");
    reject(&events, 0, |e| e.command_id = Some("start".into()));
    reject(&events, 0, |e| e.timestamp_ms = -1);
    reject(&events, 0, |e| {
        array(&mut e.payload)[0] = Value::Text("invalid".into())
    });
    reject(&events, 0, |e| {
        array(&mut e.payload)[1] = Value::Text("invalid".into())
    });
    reject(&events, 1, |e| {
        e.run_id = htlk::runtime::identity::RunId::new("other".into(), &Limits::default()).unwrap()
    });
    reject(&events, 1, |e| e.event = JournalEvent::RunCreated);
    reject(&events, 1, |e| e.record_version = "0.2");
    reject(&events, 1, |e| e.timestamp_ms = events[0].timestamp_ms - 1);
    let mut duplicate = events[1].clone();
    duplicate.sequence = 3;
    assert_eq!(
        rebuild(&events[..2]).apply(&duplicate, &Limits::default()),
        Err(StoreError::Corrupt)
    );
}

#[actix::test]
async fn start_receipt_requires_matching_actor_method_target_key_and_live_expiry() {
    let events = journal().await;
    reject(&events, 1, |e| e.causation = "stop_run".into());
    reject(&events, 1, |e| e.command_id = None);
    for (index, bad) in [
        (0, Value::Text("bob".into())),
        (1, Value::Text("cancel_run".into())),
        (2, Value::Text(Digest::from_bytes([9; 32]).to_string())),
        (3, Value::Text(String::new())),
        (4, Value::Text("not-a-digest".into())),
        (5, Value::Integer(events[1].timestamp_ms)),
    ] {
        reject(&events, 1, |e| {
            array(&mut array(&mut e.payload)[1])[index] = bad
        });
    }
}

fn body(event: &mut JournalEntry) -> &mut Vec<Value> {
    array(&mut array(&mut event.payload)[0])
}

#[actix::test]
async fn ownership_replay_distinguishes_renewal_takeover_and_parking() {
    let mut events = journal().await;
    let previous = events.last().unwrap();
    let now = previous.timestamp_ms + 1;
    let lease = |event, sequence, time, fence, expiry| JournalEntry {
        event,
        sequence,
        timestamp_ms: time,
        actor: "worker".into(),
        causation: "ownership".into(),
        command_id: None,
        payload: Value::Array(vec![
            Value::Text("worker".into()),
            Value::Integer(fence),
            Value::Integer(expiry),
        ]),
        ..previous.clone()
    };
    let entries = [
        lease(JournalEvent::OwnershipAcquired, 3, now, 1, now + 10),
        lease(JournalEvent::OwnershipRenewed, 4, now + 1, 1, now + 20),
        lease(JournalEvent::OwnershipParked, 5, now + 2, 1, now + 5),
        lease(JournalEvent::OwnershipAcquired, 6, now + 5, 2, now + 30),
    ];
    events.extend(entries);
    let state = rebuild(&events);
    assert_eq!(state.header().fence, 2);
    assert_eq!(state.header().expires_at_ms, Some(now + 30));
    reject(&events, 2, |e| e.command_id = Some("claim".into()));
    reject(&events, 2, |e| e.actor = "other".into());
    reject(&events, 2, |e| {
        array(&mut e.payload)[2] = Value::Integer(now)
    });
    reject(&events, 3, |e| {
        array(&mut e.payload)[2] = Value::Integer(now + 9)
    });
    reject(&events, 3, |e| array(&mut e.payload)[1] = Value::Integer(2));
    reject(&events, 3, |e| {
        e.event = JournalEvent::OwnershipAcquired;
        array(&mut e.payload)[1] = Value::Integer(2);
    });
    reject(&events, 4, |e| e.actor = "other".into());
    reject(&events, 4, |e| e.command_id = Some("park".into()));
    reject(&events, 4, |e| e.causation = "other".into());
    reject(&events, 4, |e| {
        array(&mut e.payload)[2] = Value::Integer(now + 1)
    });
    reject(&events, 4, |e| array(&mut e.payload)[1] = Value::Integer(2));
    reject(&events, 5, |e| array(&mut e.payload)[1] = Value::Integer(1));
}

fn root(event: &mut JournalEntry) -> &mut Vec<Value> {
    array(&mut body(event)[0])
        .iter_mut()
        .map(array)
        .find(|write| write[0] == Value::Text("scope".into()))
        .unwrap()
}

#[actix::test]
async fn initialization_cannot_replace_the_root_or_rewrite_an_existing_revision() {
    let events = journal().await;
    for (index, bad) in [
        (0, Value::Null),
        (0, Value::Array(vec![])),
        (1, Value::Integer(1)),
        (1, Value::Text("succeeded".into())),
        (1, Value::Text("unknown".into())),
        (1, Value::Text("failed".into())),
        (2, Value::Array(vec![])),
        (3, Value::Null),
        (3, Value::Text("different".into())),
    ] {
        reject(&events, 1, |e| body(e)[index] = bad);
    }
    for (index, bad) in [
        (0, Value::Text("invocation".into())),
        (1, Value::Text("other".into())),
        (2, Value::Integer(1)),
        (3, Value::Integer(0)),
        (4, Value::Null),
    ] {
        reject(&events, 1, |e| root(e)[index] = bad);
    }
    reject(&events, 1, |e| {
        let writes = array(&mut body(e)[0]);
        writes.insert(0, writes[0].clone());
    });
    reject(&events, 1, |e| {
        let fields = htlk_executable::cbor::Map::try_from_entries(vec![(
            "status".into(),
            Value::Text("active".into()),
        )])
        .unwrap();
        root(e)[4] = Value::Map(fields);
    });
}
