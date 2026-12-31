use super::*;
use crate::execution::{ExecutionConfig, ExecutionEngine, ExecutionScope};

#[test]
fn an_attached_engine_parks_then_resumes_on_a_host_reply_before_its_next_poll() {
    actix::System::new().block_on(check_handoff());
}

async fn check_handoff() {
    let (runtime, context, lease) = start_scope(review_scope(&Limits::default()), 65536).await;
    let run = lease.run_id();
    let store = &runtime.store;
    let sequence = store.run_header(run).await.unwrap().sequence;
    store
        .park_run(&lease, 1000, sequence, 1000, true)
        .await
        .unwrap()
        .unwrap();
    let engine = launch(&runtime);
    let complete = async {
        engine.attach_run(run).await.unwrap();
        engine.attach_run(run).await.unwrap();
        resume(&runtime, &context, &lease).await;
    };
    let result = tokio::time::timeout(Duration::from_secs(5), complete).await;
    engine.shutdown().await.unwrap();
    result.unwrap();
}

fn launch(runtime: &Arc<Runtime>) -> ExecutionEngine {
    let config = ExecutionConfig {
        scope: ExecutionScope::Attached,
        poll_interval: Duration::from_secs(10),
        workers: 1,
        max_runs: 1,
        max_attached_runs: 1,
        ..Default::default()
    };
    let engine = ExecutionEngine::launch(runtime.clone(), config.clone()).unwrap();
    assert_eq!(
        ExecutionEngine::launch(runtime.clone(), config)
            .err()
            .unwrap()
            .code(),
        FailureCode::Profile
    );
    engine
}

async fn resume(runtime: &Runtime, context: &HostContext, lease: &RunLease) {
    let store = &runtime.store;
    let run = lease.run_id();
    while store
        .parked_deadline(run)
        .await
        .unwrap()
        .is_none_or(|at| at <= 1000)
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let parked = runtime.inspect_run(context, run).await.unwrap();
    assert!(parked.blocked);
    assert_eq!(parked.header.fence, lease.fence() + 1);
    let [wait] = parked.waits.as_slice() else {
        panic!()
    };
    runtime
        .submit_reply(context, wait.wait_id, Value::Bool(true), "answer")
        .await
        .unwrap();
    while !store.run_header(run).await.unwrap().status.is_terminal() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let done = runtime.inspect_run(context, run).await.unwrap();
    let outcome = runtime.inspect_outcome(context, run).await.unwrap();
    assert_eq!(outcome.outputs, done.outputs);
    assert_eq!(outcome.labels, done.labels);
    assert_eq!(outcome.header.sequence, done.header.sequence);
    assert_eq!(done.header.status, RunStatus::Succeeded);
    assert!(done.header.fence > parked.header.fence);
    assert!(done.waits.is_empty());
    let output = field(done.outputs.as_ref().unwrap(), "result").unwrap();
    let artifact = entry(output).unwrap().unwrap();
    assert_eq!(
        runtime
            .read_artifact(context, artifact)
            .await
            .unwrap()
            .value,
        Value::Bool(true)
    );
}
