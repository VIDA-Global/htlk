use super::*;

struct Reviewer;

impl RuntimePolicy for Reviewer {
    fn authorize(
        &self,
        context: &HostContext,
        action: Authorization<'_>,
    ) -> Result<(), RuntimeFailure> {
        if matches!(
            (&action, context.principal()),
            (Authorization::InspectRun { .. }, "no-run")
                | (Authorization::ReadBoundary { .. }, "no-wait")
        ) {
            return Err(RuntimeFailure::new(FailureCode::Policy));
        }
        if let Authorization::SubmitReply {
            authority,
            policy_version,
            requesting_principal,
            topic,
            ..
        } = action
        {
            assert_eq!((authority, policy_version), ("host", "0.1"));
            assert_eq!((requesting_principal, topic), ("alice", "review"));
            if context.principal() != "reviewer" {
                return Err(RuntimeFailure::new(FailureCode::Policy));
            }
        }
        Ok(())
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: htlk_executable::digest::Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        unreachable!("reply replay must not reclassify run inputs")
    }
}

#[actix::test]
async fn open_wait_checks_sequence_and_both_permissions() {
    let (mut runtime, requester, lease, wait) = waiting_run().await;
    let run = lease.run_id();
    let full = runtime.inspect_run(&requester, run).await.unwrap();
    assert!(
        runtime
            .inspect_outcome(&requester, run)
            .await
            .unwrap()
            .outputs
            .is_none()
    );
    let seq = full.header.sequence;
    let selected = runtime
        .inspect_open_wait(&requester, run, wait, seq)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selected.wait_id, full.waits[0].wait_id);
    assert_eq!(selected.generation, full.waits[0].generation);
    assert_eq!(selected.purpose, full.waits[0].purpose);
    assert!(
        runtime
            .inspect_open_wait(&requester, run, wait, seq - 1)
            .await
            .unwrap()
            .is_none()
    );
    let original = runtime.policy.clone();
    Arc::get_mut(&mut runtime).unwrap().policy = Arc::new(Reviewer);
    for who in ["no-run", "no-wait"] {
        let actor = HostContext::new(who.into(), &runtime.config.limits).unwrap();
        assert_eq!(
            runtime
                .inspect_outcome(&actor, run)
                .await
                .unwrap_err()
                .code(),
            FailureCode::Policy
        );
        assert_eq!(
            runtime
                .inspect_open_wait(&actor, run, wait, seq)
                .await
                .unwrap_err()
                .code(),
            FailureCode::Policy
        );
    }
    Arc::get_mut(&mut runtime).unwrap().policy = original;
    accept_reply(&runtime, &requester, &lease, wait).await;
    let now = runtime.store.run_header(run).await.unwrap().sequence;
    assert!(
        runtime
            .inspect_open_wait(&requester, run, wait, now)
            .await
            .unwrap()
            .is_none()
    );
}

#[actix::test]
async fn accepted_reply_replay_requires_current_grants_frozen_routing_and_the_same_value() {
    let (mut runtime, requester, lease, wait) = waiting_run().await;
    accept_reply(&runtime, &requester, &lease, wait).await;
    Arc::get_mut(&mut runtime).unwrap().policy = Arc::new(Reviewer);
    let reviewer = HostContext::new("reviewer".into(), &runtime.config.limits).unwrap();
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let replay = async |actor: &HostContext, value| {
        runtime
            .submit_reply(actor, wait, Value::Bool(value), "new-key")
            .await
    };
    assert_eq!(
        replay(&requester, false).await.unwrap_err().code(),
        FailureCode::Policy
    );
    assert_eq!(
        replay(&reviewer, true).await.unwrap_err().code(),
        FailureCode::IdempotencyConflict
    );
    let accepted = replay(&reviewer, false).await.unwrap();
    assert_eq!(accepted.wait_id, wait);
    assert_eq!(accepted.disposition, "accepted");
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        before
    );
}
