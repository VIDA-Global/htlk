use super::*;
use crate::execution::control::{Target, stop};
use crate::identity::{InvocationId, ScopeInstanceId};

fn descendant(
    root: &ScopeState,
    parent: &StoredRecord,
) -> (ScopeInstanceId, InvocationId, Vec<RecordWrite>) {
    let limits = Limits::default();
    let scope = ScopeInstanceId::child(parent.key.id.parse().unwrap(), &limits).unwrap();
    let node = InvocationId::new(scope, &"review".parse().unwrap(), &limits).unwrap();
    let child = replace(
        &root.record.payload,
        [("parent_invocation", Value::Text(parent.key.id.clone()))],
    )
    .unwrap();
    let invocation = replace(
        &parent.payload,
        [("scope_instance_id", Value::Text(scope.to_string()))],
    )
    .unwrap();
    (
        scope,
        node,
        vec![
            insert(RecordFamily::Scope, scope, child, false),
            insert(RecordFamily::Invocation, node, invocation, false),
        ],
    )
}

#[actix::test]
async fn stopping_one_subtree_leaves_a_sibling_wait_open_until_whole_run_cancellation() {
    let (runtime, _, lease, wait) = waiting_run().await;
    let root = root_state(&runtime, &lease).await;
    let node = |name: &str| &root.nodes[&name.parse::<Identifier>().unwrap()];
    let target = node("consume");
    let (affected, child, mut writes) = descendant(&root, target);
    let (sibling, other, additional) = descendant(&root, node("review"));
    writes.extend(additional);
    commit(&runtime, &lease, "children".into(), writes, None)
        .await
        .unwrap();
    let read = async |family, id: String| {
        runtime
            .store
            .record(lease.run_id(), &key(family, id))
            .await
            .unwrap()
    };
    let nested = read(RecordFamily::Invocation, child.to_string()).await;
    let (leaf, grandchild, deeper) = descendant(&root, &nested);
    commit(&runtime, &lease, "grandchild".into(), deeper, None)
        .await
        .unwrap();
    let open = read(RecordFamily::Wait, wait.to_string()).await;
    let cancel = async |target| {
        stop(
            &runtime,
            &lease,
            target,
            FailureCode::Cancelled,
            true,
            vec![],
        )
        .await
        .unwrap()
    };
    cancel(Target::Invocation(target.key.id.clone())).await;
    assert_eq!(read(RecordFamily::Wait, wait.to_string()).await, open);
    for (scope, invocation, closed) in [
        (affected, child, true),
        (leaf, grandchild, true),
        (sibling, other, false),
    ] {
        let child = read(RecordFamily::Scope, scope.to_string()).await;
        let node = read(RecordFamily::Invocation, invocation.to_string()).await;
        assert_eq!(child.final_record, closed);
        assert_eq!(node.final_record, closed);
    }
    let header = async || runtime.store.run_header(lease.run_id()).await.unwrap();
    let active = header().await;
    assert!(!active.status.is_terminal());
    cancel(Target::Invocation(target.key.id.clone())).await;
    assert_eq!(header().await, active);
    cancel(Target::Run).await;
    let terminal = header().await;
    assert_eq!(terminal.status, RunStatus::Cancelled);
    let closed = read(RecordFamily::Wait, wait.to_string()).await;
    assert!(closed.final_record);
    assert_eq!(string(&closed.payload, "state").unwrap(), "cancelled");
    reject_late_reply(&runtime, wait).await;
    cancel(Target::Run).await;
    assert_eq!(header().await, terminal);
    assert_replay(&runtime, &lease).await;
}

async fn reject_late_reply(runtime: &Runtime, wait: WaitId) {
    let actor = HostContext::new("alice".into(), &runtime.config.limits).unwrap();
    let error = runtime
        .submit_reply(&actor, wait, Value::Bool(true), "closed")
        .await
        .unwrap_err();
    assert_eq!(error.code(), FailureCode::Cancelled);
}
