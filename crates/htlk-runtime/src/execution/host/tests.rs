use super::*;
mod approvals;
use crate::clock::CoordinatorClock;
use crate::execution::coordinator::tests::for_lease;

#[actix::test]
async fn only_an_idle_waiting_reply_can_take_the_resident_projection() {
    let (runtime, context, lease, wait) = step::tests::waiting_run().await;
    let command = reply(&runtime, &lease, &context, wait, true, "answer");
    let mut owner = for_lease(runtime, lease.clone());
    for (waiting, busy, cancel, detached) in [
        (true, false, false, true),
        (true, true, false, false),
        (false, false, false, false),
        (true, false, true, false),
    ] {
        owner.working = Some(Default::default());
        owner.busy = busy;
        owner.state = if waiting {
            CoordinationState::Waiting {
                lease: lease.clone(),
                wake_at: 1500,
            }
        } else {
            CoordinationState::Ready(lease.clone())
        };
        let mut msg = command.clone();
        if cancel {
            msg.operation = Operation::Cancel { reason: "stop".into() };
        }
        // Hold the future before validation. A concurrent command cannot
        // reuse a projection while its reply is awaiting authorization.
        let _pending = owner.handle(msg, &mut Context::new());
        assert_eq!(owner.working.is_none(), detached);
    }
}

#[actix::test]
async fn waiting_owner_resumes_on_acceptance_and_stops_on_lost_authority_or_cancellation() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut owner = for_lease(runtime, lease.clone());
    for (cancel, result, stopped) in [
        (false, Err(StoreError::Conflict.into()), false),
        (true, Err(StoreError::Conflict.into()), false),
        (false, Err(StoreError::Fenced.into()), true),
        (false, Err(StoreError::CommitUnknown.into()), true),
        (false, Err(StoreError::Terminal.into()), true),
        (true, Ok(Value::Null), true),
        (false, Ok(Value::Null), false),
    ] {
        let mut ctx = Context::new();
        owner.state = CoordinationState::Waiting {
            lease: lease.clone(),
            wake_at: 1500,
        };
        owner.after_command(&mut ctx, true, cancel, &result);
        assert_eq!(ctx.state().alive(), !stopped);
        if !stopped {
            assert_eq!(
                matches!(owner.state, CoordinationState::Ready(_)),
                result.is_ok()
            );
            assert_eq!(owner.state.lease(), Some(&lease));
        }
    }
    // A ready worker owns reconciliation of its own in-flight proposal.
    let mut ctx = Context::new();
    owner.after_command(&mut ctx, false, false, &Err(StoreError::Fenced.into()));
    assert!(ctx.state().alive());
}

#[actix::test]
async fn corrupt_parked_wait_cannot_be_cancelled_or_receipted() {
    let (runtime, actor, lease, wait) = step::tests::waiting_run().await;
    let run = lease.run_id();
    let record = runtime
        .store
        .record(run, &key(RecordFamily::Wait, wait))
        .await
        .unwrap();
    let payload = replace(&record.payload, [("generation", Value::Integer(7))]).unwrap();
    step::commit(
        &runtime,
        &lease,
        "invalid-wait".into(),
        vec![update(&record, payload, false)],
        None,
    )
    .await
    .unwrap();
    let header = runtime.store.run_header(run).await.unwrap();
    runtime
        .store
        .park_run(&lease, 1000, header.sequence, 1200, false)
        .await
        .unwrap()
        .unwrap();
    let engine =
        crate::execution::ExecutionEngine::launch(runtime.clone(), Default::default()).unwrap();
    let error = runtime
        .cancel_run(&actor, run, "stop", "cancel")
        .await
        .unwrap_err();
    assert_eq!(error.code(), FailureCode::Digest);
    engine.shutdown().await.unwrap();
    let header = runtime.store.run_header(run).await.unwrap();
    assert_eq!(header.status, RunStatus::Running);
    assert!(header.owner.is_none());
    let id = receipt_key(
        &actor,
        "cancel_run",
        run.as_str(),
        "cancel",
        &runtime.config.limits,
    )
    .unwrap();
    assert!(matches!(
        runtime
            .store
            .record(run, &key(RecordFamily::Reply, id))
            .await,
        Err(StoreError::Missing)
    ));
}

fn reply(
    runtime: &Runtime,
    lease: &RunLease,
    actor: &HostContext,
    wait: WaitId,
    answer: bool,
    key: &str,
) -> Command {
    let value = Value::Bool(answer);
    let target = wait.to_string();
    let digest = host_request_digest(
        actor.principal(),
        "submit_reply",
        &target,
        &value,
        &runtime.config.limits,
    )
    .unwrap();
    Command {
        run: lease.run_id().clone(),
        context: actor.clone(),
        target,
        key: key.into(),
        digest,
        method: "submit_reply".into(),
        operation: Operation::Reply { wait, value },
    }
}

#[actix::test]
async fn competing_host_replays_cannot_advance_the_journal_or_replace_an_accepted_answer() {
    let (runtime, actor, lease, wait) = step::tests::waiting_run().await;
    let submit = |value, key| reply(&runtime, &lease, &actor, wait, value, key);
    let execute = |command| apply(runtime.clone(), lease.clone(), command);
    let command = submit(false, "first");
    let lookup = |key| runtime.reconcile_reply(&actor, wait, Value::Bool(false), key);
    assert_eq!(lookup("first").await.unwrap(), None);
    let receipt = execute(command.clone()).await.unwrap();
    assert_eq!(string(&receipt, "disposition").unwrap(), "accepted");
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let notices = runtime.store.pending_outbox(1).await.unwrap();
    assert_eq!(
        lookup("first").await.unwrap(),
        Some(ReplyReceipt::decode(wait, &receipt).unwrap())
    );
    let other = HostContext::new("another-principal".into(), &runtime.config.limits).unwrap();
    assert_eq!(
        runtime
            .reconcile_reply(&other, wait, Value::Bool(false), "first")
            .await
            .unwrap(),
        None
    );
    assert_eq!(lookup("second").await.unwrap(), None);
    assert_eq!(execute(command.clone()).await.unwrap(), receipt);
    let (saved, writes) = reply_writes(&runtime, &lease, &command, wait, &Value::Bool(false))
        .await
        .unwrap();
    assert_eq!(saved, receipt);
    assert!(writes.is_empty());
    assert_eq!(execute(submit(false, "second")).await.unwrap(), receipt);
    for key in ["first", "second"] {
        assert_eq!(
            execute(submit(true, key)).await.unwrap_err().code(),
            FailureCode::IdempotencyConflict
        );
    }
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        header
    );
    assert_eq!(runtime.store.pending_outbox(1).await.unwrap(), notices);
}

struct Deadline(i64);

#[actix::test]
async fn contradictory_retained_evidence_is_not_a_receipt() {
    let (runtime, actor, lease, wait) = step::tests::waiting_run().await;
    for field in ["principal", "method", "target", "response", "final"] {
        let command = reply(&runtime, &lease, &actor, wait, true, field);
        let response = object([("disposition", Value::Text("accepted".into()))]).unwrap();
        let mut write = receipt(&runtime, &command, response).unwrap();
        if field == "final" {
            write.final_record = false;
        } else {
            let wrong = Value::Text("other".into());
            let value = if field == "response" {
                object([("disposition", wrong)]).unwrap()
            } else {
                wrong
            };
            write.payload = replace(&write.payload, [(field, value)]).unwrap();
        }
        step::commit(
            &runtime,
            &lease,
            format!("contradiction:{field}"),
            vec![write],
            None,
        )
        .await
        .unwrap();
        let before = runtime.store.inspection_position().await.unwrap();
        assert_eq!(
            runtime
                .reconcile_reply(&actor, wait, Value::Bool(true), field)
                .await
                .unwrap_err()
                .code(),
            FailureCode::Invariant
        );
        assert_eq!(runtime.store.inspection_position().await.unwrap(), before);
    }
}

impl CoordinatorClock for Deadline {
    fn now_ms(&self) -> Result<i64, crate::failure::RuntimeFailure> {
        Ok(self.0)
    }
}

#[actix::test]
async fn queued_input_checks_terminal_run_wait_and_invocation_before_publishing() {
    for target in ["run", "invocation", "expired", "cancelled"] {
        let (runtime, actor, lease, wait) = step::tests::waiting_run().await;
        let command = reply(&runtime, &lease, &actor, wait, true, "queued");
        let record = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Wait, wait))
            .await
            .unwrap();
        let (writes, status) = match target {
            "run" => (vec![], Some(RunStatus::Cancelled)),
            "invocation" => {
                let owner = wait_invocation(&runtime, &lease, &record).await.unwrap();
                (vec![update(&owner, owner.payload.clone(), true)], None)
            },
            state => {
                let payload =
                    replace(&record.payload, [("state", Value::Text(state.into()))]).unwrap();
                (vec![update(&record, payload, true)], None)
            },
        };
        step::commit(&runtime, &lease, target.into(), writes, status)
            .await
            .unwrap();
        let before = runtime.store.run_header(lease.run_id()).await.unwrap();
        let result = reply_writes(&runtime, &lease, &command, wait, &Value::Bool(true)).await;
        let expected = if target == "expired" {
            FailureCode::WaitExpired
        } else {
            FailureCode::Cancelled
        };
        assert_eq!(result.unwrap_err().code(), expected);
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            before
        );
        assert!(recorded(&runtime, &command).await.unwrap().is_none());
    }
}

#[actix::test]
async fn input_wait_rejects_approval_and_expired_commands_without_receipts() {
    let (runtime, actor, lease, wait) = step::tests::waiting_run().await;
    let run = lease.run_id();
    let record = runtime
        .store
        .record(run, &key(RecordFamily::Wait, wait))
        .await
        .unwrap();
    let before = runtime.store.run_header(run).await.unwrap();
    let expires = number(&record.payload, "expires_at").unwrap();
    let runtime = Arc::new(
        Arc::into_inner(runtime)
            .unwrap()
            .with_clock(Arc::new(Deadline(expires))),
    );
    assert_eq!(
        runtime
            .submit_approval(&actor, wait, Digest::from_bytes([8; 32]), true, "approve")
            .await
            .unwrap_err()
            .code(),
        FailureCode::Policy
    );
    assert_eq!(
        runtime
            .cancel_run(&actor, run, "stop", "")
            .await
            .unwrap_err()
            .code(),
        FailureCode::Input
    );
    for (key, code) in [
        ("", FailureCode::Input),
        ("expired", FailureCode::WaitExpired),
    ] {
        assert_eq!(
            runtime
                .submit_reply(&actor, wait, Value::Bool(false), key)
                .await
                .unwrap_err()
                .code(),
            code
        );
    }
    let command = reply(&runtime, &lease, &actor, wait, false, "expired");
    assert_eq!(
        apply(runtime.clone(), lease.clone(), command.clone())
            .await
            .unwrap_err()
            .code(),
        FailureCode::WaitExpired
    );
    assert!(recorded(&runtime, &command).await.unwrap().is_none());
    assert_eq!(runtime.store.run_header(run).await.unwrap(), before);
    assert_eq!(
        runtime.store.record(run, &record.key).await.unwrap(),
        record
    );
}
