use super::*;
use crate::store::{JournalEntry, JournalEvent, StoreError};

fn fields(value: &mut Value) -> &mut [Value] {
    let Value::Array(values) = value else {
        panic!("expected journal array")
    };
    values
}

#[actix::test]
async fn replay_requires_the_original_start_authority_and_matching_root_checkpoint() {
    let (runtime, _, lease, _) = waiting_run().await;
    let event = async |after| {
        runtime
            .store
            .journal(lease.run_id(), after, 1)
            .await
            .unwrap()
            .remove(0)
    };
    let created = event(0).await;
    let initial = event(1).await;
    assert_eq!(initial.event, JournalEvent::RunInitialized);
    let limits = &runtime.config.limits;
    let begin = || ReplayState::begin(&created, limits).unwrap();
    let reject = |changed: JournalEntry| {
        assert_eq!(begin().apply(&changed, limits), Err(StoreError::Corrupt));
    };
    let mut replay = begin();
    replay.apply(&initial, limits).unwrap();
    let receipt = replay.start_receipt().unwrap();
    assert_eq!(receipt.principal, "alice");
    assert_eq!(receipt.idempotency_key, "start");
    assert_eq!(receipt.fingerprint, replay.header().fingerprint);
    for (field, value) in [("status", "failed"), ("origin_executable", "other")] {
        let mut changed = initial.clone();
        let body = fields(&mut changed.payload);
        let writes = fields(&mut fields(&mut body[0])[0]);
        let scope = writes
            .iter_mut()
            .map(fields)
            .find(|w| w[0] == Value::Text(RecordFamily::Scope.as_str().into()))
            .unwrap();
        scope[4] = replace(&scope[4], [(field, Value::Text(value.into()))]).unwrap();
        reject(changed);
    }
    for (index, value) in [(0, "other"), (1, "resume"), (2, "other"), (3, "")] {
        let mut changed = initial.clone();
        fields(&mut fields(&mut changed.payload)[1])[index] = Value::Text(value.into());
        if index == 3 {
            changed.command_id = Some(String::new());
        }
        reject(changed);
    }
    let mut changed = initial.clone();
    changed.causation = "resume".into();
    reject(changed);
    let mut changed = initial.clone();
    changed.command_id = None;
    reject(changed);
    let mut late = begin();
    let mut claim = event(2).await;
    claim.sequence = 2;
    late.apply(&claim, limits).unwrap();
    let mut delayed = initial;
    delayed.sequence = 3;
    assert_eq!(late.apply(&delayed, limits), Err(StoreError::Corrupt));
}
