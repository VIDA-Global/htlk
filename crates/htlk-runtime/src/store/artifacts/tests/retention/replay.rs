use super::*;
use crate::store::{JournalEntry, ReplayState};

fn replay(events: &[JournalEntry], last: &JournalEntry) -> Result<ReplayState, StoreError> {
    let limits = &Limits::default();
    let mut state = ReplayState::begin(&events[0], limits)?;
    for entry in &events[1..] {
        state.apply(entry, limits)?;
    }
    state.apply(last, limits)?;
    Ok(state)
}

fn row(event: &mut JournalEntry) -> &mut [Value] {
    let Value::Array(body) = &mut event.payload else {
        panic!()
    };
    let Value::Array(writes) = &mut body[0] else {
        panic!()
    };
    let Value::Array(write) = &mut writes[0] else {
        panic!()
    };
    write
}

#[actix::test]
async fn replayed_expiry_requires_the_original_identity_labels_and_expiry_authority() {
    let (store, artifact, lease) = published().await;
    finish(&store, &lease).await;
    let outcome = store
        .expire_artifact(artifact.metadata(), "owner", 5, 0)
        .await
        .unwrap();
    assert_eq!(outcome, RetentionDisposition::Expired { at_ms: 5 });
    let events = store.journal(lease.run_id(), 0, 8).await.unwrap();
    let (last, prefix) = events.split_last().unwrap();
    let state = replay(prefix, last).unwrap();
    assert_eq!(
        state.header(),
        &store.run_header(lease.run_id()).await.unwrap()
    );
    let original = write(&artifact);
    assert_eq!(
        state.record(&original.key).unwrap().payload,
        original.payload
    );
    for (name, value) in [
        ("influence_labels", Value::Array(vec![])),
        ("artifact_id", Value::Text("other".into())),
        ("expired_at_ms", Value::Integer(4)),
        ("reason", Value::Text("other".into())),
    ] {
        let mut event = last.clone();
        let payload = &mut row(&mut event)[4];
        let Value::Map(fields) = payload else {
            panic!()
        };
        assert!(fields.get(name).is_some());
        *payload = Value::Map(
            Map::try_from_entries(fields.iter().map(|(k, v)| {
                (
                    k.to_owned(),
                    if k == name {
                        value.clone()
                    } else {
                        v.clone()
                    },
                )
            }))
            .unwrap(),
        );
        assert!(
            matches!(replay(prefix, &event), Err(StoreError::Corrupt)),
            "{name}"
        );
    }
    let mut event = last.clone();
    event.causation = "other".into();
    assert!(matches!(replay(prefix, &event), Err(StoreError::Corrupt)));
    for (index, value) in [
        (0, Value::Text("reply".into())),
        (2, Value::Integer(1)),
        (3, Value::Bool(false)),
    ] {
        let mut event = last.clone();
        row(&mut event)[index] = value;
        assert!(matches!(replay(prefix, &event), Err(StoreError::Corrupt)));
    }
}
