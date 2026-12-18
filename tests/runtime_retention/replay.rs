//! Once bytes are gone the journal must still authenticate the exact tombstone.
use super::*;
use htlk::runtime::store::{JournalEntry, JournalEvent, StoreError};
use htlk_executable::cbor::Map;

fn prior(events: &[JournalEntry]) -> ReplayState {
    let limits = Limits::default();
    let mut state = ReplayState::begin(&events[0], &limits).unwrap();
    for event in &events[1..] {
        state.apply(event, &limits).unwrap();
    }
    state
}

fn reject(events: &[JournalEntry], change: impl FnOnce(&mut JournalEntry)) {
    let (last, prefix) = events.split_last().unwrap();
    let mut altered = last.clone();
    change(&mut altered);
    assert_eq!(
        prior(prefix).apply(&altered, &Limits::default()),
        Err(StoreError::Corrupt)
    );
}

fn array(v: &mut Value) -> &mut Vec<Value> {
    let Value::Array(values) = v else {
        panic!()
    };
    values
}

fn write(e: &mut JournalEntry) -> &mut Vec<Value> {
    array(&mut array(&mut array(&mut e.payload)[0])[0])
}

fn remove(e: &mut JournalEntry, key: &str) {
    let payload = &mut write(e)[4];
    let Value::Map(map) = payload else {
        panic!()
    };
    assert!(map.get(key).is_some());
    let entries = map
        .iter()
        .filter(|(k, _)| *k != key)
        .map(|(k, v)| (k.to_owned(), v.clone()))
        .collect::<Vec<_>>();
    *payload = Value::Map(Map::try_from_entries(entries).unwrap());
}

pub(super) fn verify(events: &[JournalEntry]) -> ReplayState {
    let receipt = events.last().unwrap();
    assert_eq!(receipt.event, JournalEvent::TerminalReceipt);
    reject(events, |e| e.actor = "other".into());
    reject(events, |e| e.causation = "other".into());
    reject(events, |e| e.command_id = None);
    let expired = &events[..events.len() - 1];
    assert_eq!(expired.last().unwrap().event, JournalEvent::ArtifactExpired);
    for key in ["artifact_id", "expired_at_ms", "reason", "influence_labels"] {
        reject(expired, |e| remove(e, key));
    }
    reject(expired, |e| e.causation = "other".into());
    reject(expired, |e| {
        array(&mut e.payload)[1] = Value::Text("failed".into())
    });
    for (index, invalid) in [
        (0, Value::Text("reply".into())),
        (2, Value::Integer(1)),
        (3, Value::Bool(false)),
        (4, Value::Null),
    ] {
        reject(expired, |e| write(e)[index] = invalid);
    }
    // Neither terminal-only decision can be inserted into a live prefix.
    for last in [receipt, expired.last().unwrap()] {
        let mut early = last.clone();
        early.sequence = 3;
        assert_eq!(
            prior(&events[..2]).apply(&early, &Limits::default()),
            Err(StoreError::Corrupt)
        );
    }
    prior(events)
}
