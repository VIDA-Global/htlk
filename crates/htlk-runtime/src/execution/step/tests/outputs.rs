use super::*;
use crate::execution::control;

async fn rejected(value: Value, now: i64, code: FailureCode) {
    let (runtime, actor, lease, id) = waiting_run().await;
    accept_reply(&runtime, &actor, &lease, id).await;
    let runtime = Arc::new(
        Arc::into_inner(runtime)
            .unwrap()
            .with_clock(Arc::new(Clock(now))),
    );
    let scope = root_state(&runtime, &lease).await;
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
}
