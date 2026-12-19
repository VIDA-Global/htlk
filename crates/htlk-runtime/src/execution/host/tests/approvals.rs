use super::*;
use crate::{
    execution::{approval::gate, mcp::test_tool},
    mcp::McpPolicy,
};

struct Pending {
    runtime: Arc<Runtime>,
    actor: HostContext,
    lease: RunLease,
    id: WaitId,
    request: Digest,
}

impl Pending {
    async fn invocation(&self) -> StoredRecord {
        let scope = step::tests::root_state(&self.runtime, &self.lease).await;
        scope.nodes[&"review".parse::<crate::Identifier>().unwrap()].clone()
    }

    async fn new() -> Self {
        let (runtime, actor, lease, _) = step::tests::waiting_run().await;
        let scope = step::tests::root_state(&runtime, &lease).await;
        let invocation = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
        let binding = test_tool(&runtime.config.limits);
        let policy = McpPolicy {
            approval_authority: Some("reviewer".into()),
            ..Default::default()
        };
        assert!(
            !gate(&runtime, &lease, &scope, &binding, invocation, &policy)
                .await
                .unwrap()
        );
        let current = runtime
            .store
            .record(lease.run_id(), &invocation.key)
            .await
            .unwrap();
        let id = string(&current.payload, "approval_wait")
            .unwrap()
            .parse::<WaitId>()
            .unwrap();
        let wait = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Wait, id))
            .await
            .unwrap();
        let request = digest(&wait.payload, "request_digest").unwrap();
        Self {
            runtime,
            actor,
            lease,
            id,
            request,
        }
    }

    async fn submit(&self, request: Digest, allow: bool, key: &str) -> Result<Value, RuntimeError> {
        let target = self.id.to_string();
        let args = Value::Array(vec![Value::Text(request.to_string()), Value::Bool(allow)]);
        let digest = host_request_digest(
            self.actor.principal(),
            "submit_approval",
            &target,
            &args,
            &self.runtime.config.limits,
        )
        .unwrap();
        let command = Command {
            run: self.lease.run_id().clone(),
            context: self.actor.clone(),
            target,
            key: key.into(),
            digest,
            method: "submit_approval".into(),
            operation: Operation::Approval {
                wait: self.id,
                request,
                allow,
            },
        };
        apply(self.runtime.clone(), self.lease.clone(), command).await
    }
}

#[actix::test]
async fn queued_decisions_cannot_cross_purpose_or_outlive_their_current_invocation() {
    for change in ["final", "superseded", "expired"] {
        let p = Pending::new().await;
        let node = p.invocation().await;
        let wait = p
            .runtime
            .store
            .record(p.lease.run_id(), &key(RecordFamily::Wait, p.id))
            .await
            .unwrap();
        let (write, expected) = match change {
            "final" => (
                update(&node, node.payload.clone(), true),
                FailureCode::Policy,
            ),
            "superseded" => {
                let payload = replace(
                    &node.payload,
                    [("approval_wait", Value::Text("replacement".into()))],
                )
                .unwrap();
                (update(&node, payload, false), FailureCode::Policy)
            },
            _ => {
                let payload =
                    replace(&wait.payload, [("state", Value::Text("expired".into()))]).unwrap();
                (update(&wait, payload, true), FailureCode::ApprovalDenied)
            },
        };
        step::commit(&p.runtime, &p.lease, change.into(), vec![write], None)
            .await
            .unwrap();
        let before = p.runtime.store.run_header(p.lease.run_id()).await.unwrap();
        let command = reply(&p.runtime, &p.lease, &p.actor, p.id, true, "input");
        let result = apply(p.runtime.clone(), p.lease.clone(), command).await;
        assert_eq!(result.unwrap_err().code(), FailureCode::Policy);
        assert_eq!(
            p.submit(p.request, true, "approve")
                .await
                .unwrap_err()
                .code(),
            expected
        );
        assert_eq!(
            p.runtime.store.run_header(p.lease.run_id()).await.unwrap(),
            before
        );
    }
}

#[actix::test]
async fn approval_expiration_closes_only_its_invocation_and_distinguishes_other_waits() {
    let p = Pending::new().await;
    let node = p.invocation().await;
    let code = control::node_timeout_code(&p.runtime, &p.lease, &node)
        .await
        .unwrap();
    assert_eq!(code, FailureCode::ApprovalDenied);
    let stop = |id| {
        control::stop(
            &p.runtime,
            &p.lease,
            control::Target::Invocation(id),
            code,
            false,
            vec![],
        )
    };
    let header = || p.runtime.store.run_header(p.lease.run_id());
    let before = header().await.unwrap();
    stop("unrelated".into()).await.unwrap();
    assert_eq!(header().await.unwrap(), before);
    stop(node.key.id.clone()).await.unwrap();
    let after = header().await.unwrap();
    assert!(!after.status.is_terminal() && after.sequence > before.sequence);
    let failed = p
        .runtime
        .store
        .record(p.lease.run_id(), &node.key)
        .await
        .unwrap();
    assert!(failed.final_record);
    assert_eq!(
        string(field(&failed.payload, "failure").unwrap(), "code").unwrap(),
        "E_APPROVAL_DENIED"
    );
    let waits = control::all(&p.runtime, &p.lease, RecordFamily::Wait)
        .await
        .unwrap();
    assert_eq!(waits.len(), 2);
    for wait in waits {
        assert!(wait.final_record);
        let expected = if wait.key.id == p.id.to_string() {
            "expired"
        } else {
            "cancelled"
        };
        assert_eq!(string(&wait.payload, "state").unwrap(), expected);
    }
    stop(node.key.id).await.unwrap();
    assert_eq!(header().await.unwrap(), after);
}

#[actix::test]
async fn ordinary_timeout_after_approval_never_reclassifies_a_completed_decision() {
    for allow in [true, false] {
        let p = Pending::new().await;
        let original = p.invocation().await;
        p.submit(p.request, allow, "decision").await.unwrap();
        let current = p
            .runtime
            .store
            .record(p.lease.run_id(), &original.key)
            .await
            .unwrap();
        let classify = async |node: &StoredRecord| {
            control::node_timeout_code(&p.runtime, &p.lease, node)
                .await
                .unwrap()
        };
        assert_eq!(classify(&current).await, FailureCode::Timeout);
        // A scheduler can still hold the original waiting snapshot while the
        // decision transaction has already committed its authoritative row.
        assert_eq!(
            classify(&original).await,
            if allow {
                FailureCode::Timeout
            } else {
                FailureCode::ApprovalDenied
            }
        );
        assert_eq!(current.final_record, !allow);
    }
}

#[actix::test]
async fn approval_receipts_bind_the_exact_decision_even_for_a_new_command_key() {
    for allow in [true, false] {
        let p = Pending::new().await;
        let header = || p.runtime.store.run_header(p.lease.run_id());
        let before = header().await.unwrap();
        let lookup = |decision, key| {
            p.runtime
                .reconcile_approval(&p.actor, p.id, p.request, decision, key)
        };
        assert_eq!(lookup(allow, "first").await.unwrap(), None);
        assert_eq!(
            p.runtime
                .submit_approval(&p.actor, p.id, p.request, allow, "")
                .await
                .unwrap_err()
                .code(),
            FailureCode::Input
        );
        assert_eq!(
            p.submit(Digest::from_bytes([0; 32]), allow, "first")
                .await
                .unwrap_err()
                .code(),
            FailureCode::Policy
        );
        assert_eq!(header().await.unwrap(), before);
        let accepted = p.submit(p.request, allow, "first").await.unwrap();
        assert_eq!(
            string(&accepted, "disposition").unwrap(),
            if allow {
                "allow"
            } else {
                "deny"
            }
        );
        let after = header().await.unwrap();
        assert!(after.sequence > before.sequence);
        assert_eq!(
            lookup(allow, "first").await.unwrap(),
            Some(ReplyReceipt::decode(p.id, &accepted).unwrap())
        );
        assert_eq!(lookup(allow, "new").await.unwrap(), None);
        assert_eq!(
            lookup(!allow, "first").await.unwrap_err().code(),
            FailureCode::IdempotencyConflict
        );
        for key in ["first", "new"] {
            assert_eq!(p.submit(p.request, allow, key).await.unwrap(), accepted);
            assert_eq!(
                p.submit(p.request, !allow, key).await.unwrap_err().code(),
                FailureCode::IdempotencyConflict
            );
        }
        assert_eq!(header().await.unwrap(), after);
    }
}

#[actix::test]
async fn an_approval_expires_at_the_same_instant_on_both_sides_of_the_owner_queue() {
    let mut p = Pending::new().await;
    let wait = p
        .runtime
        .store
        .record(p.lease.run_id(), &key(RecordFamily::Wait, p.id))
        .await
        .unwrap();
    let expires = number(&wait.payload, "expires_at").unwrap();
    p.runtime = Arc::new(
        Arc::into_inner(p.runtime)
            .unwrap()
            .with_clock(Arc::new(Deadline(expires))),
    );
    let before = p.runtime.store.run_header(p.lease.run_id()).await.unwrap();
    let host = p
        .runtime
        .submit_approval(&p.actor, p.id, p.request, true, "late")
        .await
        .unwrap_err();
    assert_eq!(host.code(), FailureCode::ApprovalDenied);
    assert_eq!(
        p.submit(p.request, true, "late").await.unwrap_err().code(),
        FailureCode::ApprovalDenied
    );
    assert_eq!(
        p.runtime.store.run_header(p.lease.run_id()).await.unwrap(),
        before
    );
}
