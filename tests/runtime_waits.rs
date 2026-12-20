//! Real wait/reply/cancellation transactions through the fenced actor owner.
#[path = "support/budget.rs"]
mod budget;
mod support;
#[path = "runtime_waits/suspended.rs"]
mod suspended;
use htlk::runtime::{
    Authorization, HostContext, Runtime, RuntimeConfig, RuntimePolicy,
    clock::CoordinatorClock,
    execution::{ExecutionConfig, ExecutionEngine},
    failure::{FailureCode, RuntimeFailure},
    identity::RunId,
    records::{InputValue, RunStatus, SecurityLabels},
    store::StoreConfig,
};
use htlk_executable::{
    Identifier,
    cbor::{Limits, Value},
    digest::Digest,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use support::store::TestStore as SqliteStore;
use support::{catalogs, native_compiler};

struct Policy;

impl RuntimePolicy for Policy {
    fn authorize(&self, c: &HostContext, _: Authorization<'_>) -> Result<(), RuntimeFailure> {
        if c.principal() == "alice" {
            Ok(())
        } else {
            Err(RuntimeFailure::new(FailureCode::Policy))
        }
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::new(vec!["private".into()], &Limits::default()).unwrap())
    }
}

struct Clock(AtomicI64);

impl CoordinatorClock for Clock {
    fn now_ms(&self) -> Result<i64, RuntimeFailure> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

fn context(name: &str) -> HostContext {
    HostContext::new(name.into(), &Limits::default()).unwrap()
}

async fn setup() -> (
    Arc<Runtime>,
    ExecutionEngine,
    Arc<Clock>,
    RunId,
    SqliteStore,
) {
    setup_with(
        SqliteStore::in_memory(StoreConfig::default())
            .await
            .unwrap(),
        None,
    )
    .await
}

async fn setup_with(
    store: SqliteStore,
    budget: Option<Arc<dyn htlk::runtime::execution::ProcessingBudget>>,
) -> (
    Arc<Runtime>,
    ExecutionEngine,
    Arc<Clock>,
    RunId,
    SqliteStore,
) {
    let (compiler, registry) = native_compiler();
    let result=compiler.compile_source(r#"ir_version="0.1" graph test.wait{inputs={request=json} outputs={value=string}nodes{review=wait(string){topic="review" timeout_ms=500}}edges{edge request{from=inputs.request to=review.inputs.request} edge reply{from=review.outputs.value to=outputs.value}}}"#,&catalogs()).unwrap();
    let clock = Arc::new(Clock(AtomicI64::new(1000)));
    let runtime = Runtime::new(
        store.clone(),
        Arc::new(registry),
        Arc::new(Policy),
        RuntimeConfig::default(),
    )
    .unwrap()
    .with_clock(clock.clone());
    let runtime = Arc::new(match budget {
        Some(budget) => runtime.with_processing_budget(budget),
        None => runtime,
    });
    runtime
        .register_graph(&context("alice"), &result.executable_bytes, &[])
        .await
        .unwrap();
    let engine = ExecutionEngine::launch(
        runtime.clone(),
        ExecutionConfig {
            poll_interval: Duration::from_millis(2),
            ..Default::default()
        },
    )
    .unwrap();
    let run = runtime
        .start_run(
            &context("alice"),
            result.fingerprint,
            &BTreeMap::from([(
                "request".parse().unwrap(),
                InputValue::Inline(Value::Text("question".into())),
            )]),
            "start",
            None,
        )
        .await
        .unwrap()
        .run_id;
    (runtime, engine, clock, run, store)
}

async fn open(runtime: &Runtime, run: &RunId) -> htlk::runtime::identity::WaitId {
    for _ in 0..1000 {
        let view = runtime.inspect_run(&context("alice"), run).await.unwrap();
        if let Some(wait) = view.waits.first() {
            return wait.wait_id;
        }
        actix::clock::sleep(Duration::from_millis(2)).await;
    }
    panic!("wait did not open")
}

async fn terminal(runtime: &Runtime, run: &RunId) -> RunStatus {
    for _ in 0..1000 {
        let view = runtime.inspect_run(&context("alice"), run).await.unwrap();
        if view.header.status.is_terminal() {
            return view.header.status;
        }
        actix::clock::sleep(Duration::from_millis(2)).await;
    }
    panic!("run did not terminate")
}

#[test]
fn parked_waits_release_the_only_execution_slot() {
    actix::System::new().block_on(async {
        let (runtime, engine, _, first, store) = setup().await;
        let caller = context("alice");
        let first_wait = open(&runtime, &first).await;
        let config = ExecutionConfig {
            max_runs: 1,
            workers: 1,
            poll_interval: Duration::from_millis(2),
            ..Default::default()
        };
        let wait_for_park = |run: RunId| {
            let store = store.clone();
            async move {
                let until = std::time::Instant::now() + Duration::from_secs(20);
                loop {
                    let header = store.run_header(&run).await.unwrap();
                    if header.owner.is_none() && header.fence > 0 {
                        return header;
                    }
                    assert!(
                        std::time::Instant::now() < until,
                        "wait did not park: {header:?}"
                    );
                    actix::clock::sleep(Duration::from_millis(5)).await;
                }
            }
        };
        let first_header = wait_for_park(first.clone()).await;
        engine.shutdown().await.unwrap();
        let engine = ExecutionEngine::launch(runtime.clone(), config).unwrap();
        let inputs = BTreeMap::from([(
            "request".parse().unwrap(),
            InputValue::Inline(Value::Text("queued".into())),
        )]);
        let mut others = Vec::new();
        for i in 0..6 {
            others.push(
                runtime
                    .start_run(
                        &caller,
                        first_header.fingerprint,
                        &inputs,
                        &format!("queued-{i}"),
                        None,
                    )
                    .await
                    .unwrap()
                    .run_id,
            );
        }
        let mut parked = Vec::new();
        for run in others {
            parked.push(wait_for_park(run).await);
        }
        runtime
            .submit_reply(
                &caller,
                first_wait,
                Value::Text("accepted".into()),
                "resume",
            )
            .await
            .unwrap();
        assert_eq!(terminal(&runtime, &first).await, RunStatus::Succeeded);
        assert!(store.run_header(&first).await.unwrap().fence > first_header.fence);
        for unchanged in parked {
            assert_eq!(
                store.run_header(&unchanged.run_id).await.unwrap(),
                unchanged
            );
        }
        engine.shutdown().await.unwrap();
    });
}

#[test]
fn reply_type_policy_and_idempotency_are_checked_without_holding_workers() {
    actix::System::new().block_on(async {
        let (runtime, engine, clock, run, store) = setup().await;
        let wait = open(&runtime, &run).await;
        assert_eq!(
            runtime
                .submit_reply(&context("bob"), wait, Value::Text("answer".into()), "reply")
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::Policy
        );
        assert_eq!(
            runtime
                .submit_reply(&context("alice"), wait, Value::Integer(7), "reply")
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::Input
        );
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("answer".into()),
                    "reply"
                )
                .await
                .unwrap()
                .disposition,
            "accepted"
        );
        assert_eq!(terminal(&runtime, &run).await, RunStatus::Succeeded);
        engine.shutdown().await.unwrap();
        let before = store.run_header(&run).await.unwrap();
        let receipt = runtime
            .cancel_run(&context("alice"), &run, "already complete", "terminal-noop")
            .await
            .unwrap();
        assert_eq!(receipt.status, RunStatus::Succeeded);
        let after = store.run_header(&run).await.unwrap();
        assert_eq!(after.sequence, before.sequence + 1);
        assert_eq!(
            runtime
                .cancel_run(&context("alice"), &run, "already complete", "terminal-noop")
                .await
                .unwrap(),
            receipt
        );
        assert_eq!(
            store.run_header(&run).await.unwrap().sequence,
            after.sequence
        );
        assert_eq!(
            runtime
                .cancel_run(&context("alice"), &run, "changed", "terminal-noop")
                .await
                .unwrap_err()
                .code(),
            FailureCode::IdempotencyConflict
        );
        let entries = store.journal(&run, 0, 100).await.unwrap();
        let mut replay =
            htlk::runtime::store::ReplayState::begin(&entries[0], &Limits::default()).unwrap();
        for entry in &entries[1..] {
            replay.apply(entry, &Limits::default()).unwrap();
        }
        assert_eq!(replay.header(), &after);
        clock.0.store(9000, Ordering::SeqCst);
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("answer".into()),
                    "reply"
                )
                .await
                .unwrap()
                .disposition,
            "accepted"
        );
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("changed".into()),
                    "reply"
                )
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::IdempotencyConflict
        );
    })
}

#[test]
fn cancellation_closes_waits_and_expiry_is_not_an_approval_or_success() {
    actix::System::new().block_on(async {
        let (runtime, engine, _, run, _) = setup().await;
        let wait = open(&runtime, &run).await;
        assert_eq!(
            runtime
                .cancel_run(&context("alice"), &run, "stop", "cancel")
                .await
                .unwrap()
                .status,
            RunStatus::Cancelled
        );
        assert_eq!(
            runtime
                .submit_reply(&context("alice"), wait, Value::Text("late".into()), "late")
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::Cancelled
        );
        assert_eq!(
            runtime
                .cancel_run(&context("alice"), &run, "different", "cancel")
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::IdempotencyConflict
        );
        engine.shutdown().await.unwrap();
        let (runtime, engine, clock, run, _) = setup().await;
        open(&runtime, &run).await;
        clock.0.store(1500, Ordering::SeqCst);
        assert_eq!(terminal(&runtime, &run).await, RunStatus::Failed);
        assert_eq!(
            runtime
                .cancel_run(&context("alice"), &run, "late", "after-expiry")
                .await
                .unwrap()
                .status,
            RunStatus::Failed
        );
        engine.shutdown().await.unwrap();
    })
}

#[test]
fn reconciliation_requires_the_exact_retained_command_and_never_advances_the_run() {
    actix::System::new().block_on(async {
        let (runtime, engine, clock, run, store) = setup().await;
        let wait = open(&runtime, &run).await;
        let alice = context("alice");
        let answer = Value::Text("answer".into());
        let lookup = |key| runtime.reconcile_reply(&alice, wait, answer.clone(), key);
        assert_eq!(lookup("original").await.unwrap(), None);
        let receipt = runtime
            .submit_reply(&alice, wait, answer.clone(), "original")
            .await
            .unwrap();
        assert_eq!(terminal(&runtime, &run).await, RunStatus::Succeeded);
        engine.shutdown().await.unwrap();
        clock.0.store(5000, Ordering::SeqCst);
        let before = store.inspection_position().await.unwrap();
        assert_eq!(lookup("original").await.unwrap(), Some(receipt));
        assert_eq!(lookup("another").await.unwrap(), None);
        assert_eq!(lookup("").await.unwrap_err().code(), FailureCode::Input);
        assert_eq!(
            runtime
                .reconcile_reply(&alice, wait, Value::Text("other".into()), "original")
                .await
                .unwrap_err()
                .code(),
            FailureCode::IdempotencyConflict
        );
        assert_eq!(
            runtime
                .reconcile_reply(&context("bob"), wait, answer, "original")
                .await
                .unwrap_err()
                .code(),
            FailureCode::Policy
        );
        assert_eq!(store.inspection_position().await.unwrap(), before);
    });
}

#[test]
fn accepted_waits_return_the_same_disposition_under_fresh_keys_and_reject_changed_values() {
    actix::System::new().block_on(async {
        let (runtime, engine, clock, run, store) = setup().await;
        let wait = open(&runtime, &run).await;
        assert_eq!(
            runtime
                .submit_approval(
                    &context("alice"),
                    wait,
                    Digest::from_bytes([0; 32]),
                    true,
                    "wrong-kind"
                )
                .await
                .unwrap_err()
                .code(),
            FailureCode::Policy
        );
        let accepted = runtime
            .submit_reply(
                &context("alice"),
                wait,
                Value::Text("answer".into()),
                "first",
            )
            .await
            .unwrap();
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("answer".into()),
                    "fresh-key"
                )
                .await
                .unwrap(),
            accepted
        );
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("changed".into()),
                    "changed-key"
                )
                .await
                .unwrap_err()
                .code(),
            FailureCode::IdempotencyConflict
        );
        assert_eq!(terminal(&runtime, &run).await, RunStatus::Succeeded);
        let terminal_header = store.run_header(&run).await.unwrap();
        clock.0.store(9000, Ordering::SeqCst);
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("answer".into()),
                    "terminal-fresh-key"
                )
                .await
                .unwrap(),
            accepted
        );
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("changed".into()),
                    "terminal-changed-key"
                )
                .await
                .unwrap_err()
                .code(),
            FailureCode::IdempotencyConflict
        );
        let after = store.run_header(&run).await.unwrap();
        assert_eq!(after.status, terminal_header.status);
        assert_eq!(after.root_scope, terminal_header.root_scope);
        assert_eq!(after.fingerprint, terminal_header.fingerprint);
        engine.shutdown().await.unwrap();
        let (runtime, engine, clock, run, _) = setup().await;
        let wait = open(&runtime, &run).await;
        clock.0.store(1500, Ordering::SeqCst);
        assert_eq!(terminal(&runtime, &run).await, RunStatus::Failed);
        assert_eq!(
            runtime
                .submit_reply(
                    &context("alice"),
                    wait,
                    Value::Text("late".into()),
                    "expired-reply"
                )
                .await
                .unwrap_err()
                .code(),
            FailureCode::WaitExpired
        );
        engine.shutdown().await.unwrap();
    });
}
