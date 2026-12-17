use super::*;
use crate::mcp::{McpDelivery, McpRequest};

async fn rejected(receipt: &McpHostWorkReceipt, code: FailureCode) {
    let reply = receipt
        .invoke(McpRequest {
            response_limits: Limits::default(),
            cancellation: Arc::new(McpCancellation::new()),
            cancellation_grace_ms: 10,
            timeout_ms: 100,
            max_response_bytes: 1024,
            idempotency_key: None,
            method: "tools/call".into(),
            params: doc(r#"{"name":"blocked"}"#).value().clone(),
        })
        .await;
    assert_eq!(reply.delivery, McpDelivery::NotSent);
    assert_eq!(reply.result.unwrap_err().code(), code);
    assert!(!receipt.dispatched.load(std::sync::atomic::Ordering::SeqCst));
}

pub(super) async fn check(work: &McpHostWork) {
    let mut stopped = work.clone();
    stopped.cancellation = Arc::new(McpCancellation::new());
    stopped.cancellation.cancel();
    let result = stopped
        .run(doc("{}"), |_| async { panic!("cancelled work started") })
        .await;
    assert_eq!(result.err().unwrap().code(), FailureCode::Cancelled);
    let (_, receipt) = work
        .claim(work.record.id, Default::default(), doc("{}"))
        .await
        .unwrap();
    let owner = &work.owner;
    for (scope, generation) in [
        (McpOwnerScope::Host("other".into()), owner.generation()),
        (owner.scope().clone(), owner.generation() + 1),
    ] {
        let mut wrong = receipt.clone();
        wrong.owner =
            McpOwner::new(owner.host().clone(), scope, generation, &Limits::default()).unwrap();
        rejected(&wrong, FailureCode::McpIdentity).await;
    }
    let mut expired = receipt.clone();
    expired.deadline_ms = 10;
    rejected(&expired, FailureCode::McpTimeout).await;
    let mut stopped = receipt.clone();
    stopped.cancellation = Arc::new(McpCancellation::new());
    stopped.cancellation.cancel();
    rejected(&stopped, FailureCode::Cancelled).await;
    let store = &work.host.persistence.store;
    store
        .cancel_mcp_work(owner, receipt.interaction_id(), 11)
        .await
        .unwrap();
    rejected(&receipt, FailureCode::Cancelled).await;
}

pub(super) async fn cancelled(work: &McpHostWork) {
    let owner = &work.owner;
    let result = work
        .host
        .recover_work(owner.host(), owner, work.record.id)
        .await;
    assert_eq!(result.err().unwrap().code(), FailureCode::EffectUncertain);
    let usage = work
        .host
        .persistence
        .store
        .mcp_owner_usage(owner)
        .await
        .unwrap();
    assert_eq!((usage.calls_spent, usage.outstanding), (1, 1));
}

#[test]
fn invalid_counters_are_not_silently_treated_as_unreported_usage() {
    for invalid in [
        Value::Integer(-1),
        Value::Bool(false),
        Value::Text("0".into()),
    ] {
        assert_eq!(
            counter(&invalid).unwrap_err().code(),
            FailureCode::McpProtocol
        );
    }
    assert_eq!(counter(&Value::Null).unwrap(), None);
    assert_eq!(counter(&Value::Integer(0)).unwrap(), Some(0));
}
