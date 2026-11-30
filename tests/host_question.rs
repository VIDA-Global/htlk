//! Public question admission, actual native wait, and typed reply across both stores.
#[allow(dead_code)]
mod support;

use htlk::{
    question::QuestionProgram,
    runtime::{
        Authorization, HostContext, Runtime, RuntimeConfig, RuntimePolicy,
        clock::CoordinatorClock,
        execution::{ExecutionConfig, ExecutionEngine, ExecutionScope},
        failure::{FailureCode, RuntimeFailure},
        records::{RunStatus, SecurityLabels},
        store::StoreConfig,
    },
};
use htlk_executable::cbor::{Limits, Value};
use std::{
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

struct Clock(AtomicI64);
impl CoordinatorClock for Clock {
    fn now_ms(&self) -> Result<i64, RuntimeFailure> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

struct Policy;
impl RuntimePolicy for Policy {
    fn authorize(
        &self,
        actor: &HostContext,
        action: Authorization<'_>,
    ) -> Result<(), RuntimeFailure> {
        if actor.principal() == "metadata-only"
            && matches!(
                action,
                Authorization::InspectRun { .. } | Authorization::ReadBoundary { .. }
            )
        {
            return Ok(());
        }
        if actor.principal() != "owner"
            || matches!(
                action,
                Authorization::DispatchMcp { .. } | Authorization::Approve { .. }
            )
        {
            return Err(RuntimeFailure::new(FailureCode::Policy));
        }
        Ok(())
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: htlk_executable::digest::Digest,
        _: &htlk_executable::Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }
}

#[actix::test]
async fn question_uses_original_deadline_native_artifact_and_exact_wait_receipt() {
    let (compiler, registry) = support::native_compiler_with_timeouts(20_000, 1000);
    let program = QuestionProgram::compile(&compiler).unwrap();
    let clock = Arc::new(Clock(AtomicI64::new(1000)));
    let store = support::store::TestStore::in_memory(StoreConfig::default())
        .await
        .unwrap();
    let runtime = Arc::new(
        Runtime::new(
            store.clone(),
            Arc::new(registry),
            Arc::new(Policy),
            RuntimeConfig::default(),
        )
        .unwrap()
        .with_clock(clock.clone()),
    );
    let owner = HostContext::new("owner".into(), &Limits::default()).unwrap();
    let outsider = HostContext::new("outsider".into(), &Limits::default()).unwrap();
    let metadata_only = HostContext::new("metadata-only".into(), &Limits::default()).unwrap();
    let prompt = "Which address?\r\n\"}} nodes{trap=mcp}";
    let request = QuestionProgram::request(prompt.into(), 5000, 20_000).unwrap();
    let different = QuestionProgram::request("Different prompt?".into(), 5000, 20_000).unwrap();
    assert_ne!(
        program.request_digest(&runtime, &owner, &request).unwrap(),
        program
            .request_digest(&runtime, &owner, &different)
            .unwrap()
    );
    assert!(
        program
            .reconcile(&runtime, &owner, &request, "original")
            .await
            .unwrap()
            .is_none()
    );
    let started = program
        .start(&runtime, &owner, &request, "original")
        .await
        .unwrap();
    let id = &started.run_id;
    assert!(
        program
            .inspect_open(&runtime, &owner, id, &request)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        program
            .start(&runtime, &owner, &request, "original")
            .await
            .unwrap(),
        started
    );
    assert!(
        program
            .start(&runtime, &owner, &different, "original")
            .await
            .is_err()
    );
    let engine = ExecutionEngine::launch(
        runtime.clone(),
        ExecutionConfig {
            scope: ExecutionScope::Attached,
            pure_batch_steps: 1,
            poll_interval: Duration::from_millis(5),
            ..Default::default()
        },
    )
    .unwrap();
    engine.attach_run(id).await.unwrap();
    let open = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match program.inspect_open(&runtime, &owner, id, &request).await {
                Ok(Some(open)) => break open,
                Ok(None) => {}
                Err(e) if e.code() == FailureCode::Fenced => {}
                Err(e) => panic!("{e}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(open.prompt, prompt);
    assert_eq!(open.wait.expires_at, 5000);
    assert_eq!(
        runtime
            .inspect_run(&metadata_only, id)
            .await
            .unwrap()
            .waits
            .len(),
        1
    );
    assert!(
        program
            .inspect_open(&runtime, &metadata_only, id, &request)
            .await
            .is_err()
    );
    let artifact = runtime
        .read_artifact(&owner, open.wait.request_artifact_id.unwrap())
        .await
        .unwrap();
    assert_eq!(artifact.value, Value::Text(prompt.into()));
    assert!(
        program
            .inspect_open(&runtime, &owner, id, &different)
            .await
            .is_err()
    );
    assert!(
        program
            .inspect_open(&runtime, &outsider, id, &request)
            .await
            .is_err()
    );
    let wait = open.wait.wait_id;
    let reply = Value::Text("Application address".into());
    assert!(
        runtime
            .submit_reply(&outsider, wait, reply.clone(), "reply")
            .await
            .is_err()
    );
    assert!(
        runtime
            .submit_reply(&owner, wait, Value::Bool(true), "typed")
            .await
            .is_err()
    );
    assert!(
        runtime
            .reconcile_reply(&owner, wait, reply.clone(), "reply")
            .await
            .unwrap()
            .is_none()
    );
    let accepted = runtime
        .submit_reply(&owner, wait, reply.clone(), "reply")
        .await
        .unwrap();
    let replay = runtime
        .reconcile_reply(&owner, wait, reply, "reply")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replay.wait_id, accepted.wait_id);
    assert_eq!(replay.disposition, "accepted");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store.run_header(id).await.unwrap().status == RunStatus::Succeeded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        program
            .inspect_open(&runtime, &owner, id, &request)
            .await
            .unwrap()
            .is_none()
    );
    clock.0.store(5000, Ordering::SeqCst);
    assert!(
        program
            .start(&runtime, &owner, &request, "different-key")
            .await
            .is_err()
    );
    assert_eq!(
        program
            .reconcile(&runtime, &owner, &request, "original")
            .await
            .unwrap(),
        Some(started)
    );
    engine.shutdown_and_confirm().await;
}
