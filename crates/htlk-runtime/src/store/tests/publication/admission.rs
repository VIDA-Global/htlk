use super::*;

#[actix::test]
async fn invalid_revisions_duplicate_targets_and_running_reentry_do_not_consume_the_command() {
    let (store, lease) = active().await;
    let before = store.run_header(lease.run_id()).await.unwrap();
    let first = write("first", None, false, 1);
    let propose = |other| transition("apply", vec![first.clone(), other], 1);
    for revision in [-1, 0, i64::MAX] {
        let invalid = propose(write("second", Some(revision), false, 2));
        assert_eq!(
            store.commit(&lease, invalid).await,
            Err(StoreError::Invalid)
        );
    }
    let duplicate = propose(write("first", None, true, 2));
    assert_eq!(
        store.commit(&lease, duplicate).await,
        Err(StoreError::Conflict)
    );
    let mut command = propose(write("second", None, true, 2));
    command.next_status = Some(RunStatus::Running);
    assert_eq!(
        store.commit(&lease, command.clone()).await,
        Err(StoreError::Terminal)
    );
    assert_eq!(store.run_header(lease.run_id()).await.unwrap(), before);
    assert_eq!(counts(&store).await, (1, 2, 2));
    command.next_status = None;
    store.commit(&lease, command).await.unwrap();
    assert_eq!(counts(&store).await, (1, 3, 3));
}

fn acceptance(raw: &str) -> Transition {
    let mut wait = write("wait", None, true, 0);
    wait.key.family = RecordFamily::Wait;
    wait.payload = htlk_executable::JsonDocument::new(raw.as_bytes(), &Limits::default())
        .unwrap()
        .value()
        .clone();
    transition("respond", vec![write("effect", None, true, 1), wait], 10)
}

#[actix::test]
async fn acceptance_needs_a_typed_future_deadline_before_any_sibling_effect_can_commit() {
    let (store, lease) = active().await;
    for raw in [
        "null",
        r#"{"state":"accepted"}"#,
        r#"{"state":"accepted","expires_at":"11"}"#,
    ] {
        assert_eq!(
            store.commit(&lease, acceptance(raw)).await,
            Err(StoreError::Invalid)
        );
    }
    for (purpose, code) in [
        ("approval", FailureCode::ApprovalDenied),
        ("input", FailureCode::WaitExpired),
    ] {
        let raw = format!(r#"{{"state":"accepted","purpose":"{purpose}","expires_at":10}}"#);
        assert_eq!(
            store.commit(&lease, acceptance(&raw)).await,
            Err(StoreError::Deadline(code))
        );
    }
    assert_eq!(counts(&store).await, (1, 2, 2));
    let valid = acceptance(r#"{"state":"accepted","purpose":"input","expires_at":11}"#);
    let key = valid.writes[0].key.clone();
    assert_eq!(
        store.record(lease.run_id(), &key).await,
        Err(StoreError::Missing)
    );
    store.commit(&lease, valid).await.unwrap();
    assert_eq!(
        store.record(lease.run_id(), &key).await.unwrap().revision,
        1
    );
}
