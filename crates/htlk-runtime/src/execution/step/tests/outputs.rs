use super::*;
use crate::execution::control;

async fn rejected(value: Value, now: i64, code: FailureCode) {
    reject_with_scope_deadline(value, now, code, None).await;
}

async fn reject_with_scope_deadline(
    value: Value,
    now: i64,
    code: FailureCode,
    deadline: Option<i64>,
) {
    let (runtime, actor, lease, id) = waiting_run().await;
    accept_reply(&runtime, &actor, &lease, id).await;
    let runtime = Arc::new(
        Arc::into_inner(runtime)
            .unwrap()
            .with_clock(Arc::new(Clock(now))),
    );
    let mut scope = root_state(&runtime, &lease).await;
    if let Some(deadline) = deadline {
        let payload = replace(
            &scope.record.payload,
            [("deadline_ms", Value::Integer(deadline))],
        )
        .unwrap();
        let write = update(&scope.record, payload, false);
        commit(&runtime, &lease, "scope-deadline".into(), vec![write], None)
            .await
            .unwrap();
        scope = root_state(&runtime, &lease).await;
    }
    let node = scope
        .definition
        .fields()
        .nodes
        .iter()
        .find(|n| n.id().as_str() == "review")
        .unwrap();
    let record = &scope.nodes[node.id()];
    let artifacts = || control::all(&runtime, &lease, RecordFamily::Artifact);
    let before = artifacts().await.unwrap();
    let values = object([("value", value)]).unwrap();
    accept_node(
        &runtime,
        &lease,
        &scope,
        node,
        record,
        OutputProposal {
            values: &values,
            influence: Default::default(),
            parents: vec![],
        },
    )
    .await
    .unwrap();
    let result = runtime
        .store
        .record(lease.run_id(), &record.key)
        .await
        .unwrap();
    assert!(result.final_record);
    assert_eq!(
        failure(&result.payload, &runtime.config.limits)
            .unwrap()
            .code(),
        code
    );
    assert_eq!(artifacts().await.unwrap(), before);
    assert_replay(&runtime, &lease).await;
}

fn proposed(value: Value) -> Value {
    object([("state", Value::Text("present".into())), ("value", value)]).unwrap()
}

#[actix::test]
async fn missing_and_mistyped_required_outputs_have_distinct_failures_without_publication() {
    rejected(absent().unwrap(), 1000, FailureCode::OutputMissing).await;
    rejected(proposed(Value::Integer(0)), 1000, FailureCode::OutputSchema).await;
}

#[actix::test]
async fn an_accepted_reply_does_not_authorize_publication_at_the_deadline() {
    rejected(proposed(Value::Bool(false)), 1500, FailureCode::Timeout).await;
    reject_with_scope_deadline(
        proposed(Value::Bool(true)),
        1100,
        FailureCode::Timeout,
        Some(1100),
    )
    .await;
}

#[actix::test]
async fn a_pending_output_may_record_its_guard_but_cannot_settle_the_scope() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    assert!(close_scope(&runtime, &lease, &scope).await.unwrap());
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert!(!header.status.is_terminal());
    let current = root_state(&runtime, &lease).await;
    assert_eq!(current.record, scope.record);
    assert!(!close_scope(&runtime, &lease, &current).await.unwrap());
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        header
    );
    assert_replay(&runtime, &lease).await;
}
