use super::*;
use htlk::{
    compiler::{JoinEdge, JoinEndpoint, JoinOperand, JoinOutput, JoinSpec},
    runtime::{
        execution::{CloseWait, ExtensionRequest},
        identity::{RunId, WaitId},
    },
};
use htlk_executable::digest::Digest;

const PLANNING: &str = r#"ir_version="0.1" graph test.planning {
    inputs={} outputs={answer=boolean}
    nodes { args=eval(json,{}) reply=wait(boolean){topic="plan" timeout_ms=900} }
    edges { edge args {from=args.outputs.value to=reply.inputs.request}
            edge answer {from=reply.outputs.value to=outputs.answer} }
}"#;
const ADDED: &str = r#"ir_version="0.1" graph test.added {
    inputs={answer=boolean} outputs={value=boolean}
    nodes { copy=eval(boolean,inputs.answer){inputs={answer=boolean}} }
    edges { edge answer {from=inputs.answer to=copy.inputs.answer}
            edge result {from=copy.outputs.value to=outputs.value} }
}"#;

fn join() -> JoinSpec {
    let endpoint = |graph, port: &str| JoinEndpoint { graph, port: port.into() };
    JoinSpec {
        id: "test.composed".into(),
        left_alias: "plan".into(),
        right_alias: "added".into(),
        edges: vec![JoinEdge {
            id: "answer".into(),
            from: endpoint(JoinOperand::Left, "answer"),
            to: endpoint(JoinOperand::Right, "answer"),
        }],
        inputs: vec![],
        outputs: vec![JoinOutput {
            name: "value".into(),
            from: endpoint(JoinOperand::Right, "value"),
        }],
    }
}

async fn window(host: &Runtime, run: &RunId) -> WaitId {
    let deadline = e2e::observation_deadline();
    loop {
        let view = e2e::inspect(host, run).await;
        if let Some(wait) = view.waits.iter().find(|w| w.state == "open") {
            return wait.wait_id;
        }
        assert!(!view.header.status.is_terminal() && std::time::Instant::now() < deadline);
        actix::clock::sleep(std::time::Duration::from_millis(2)).await;
    }
}

async fn proposal(
    host: &Runtime,
    old: Digest,
    new: Digest,
    key: &str,
) -> (RunId, ExtensionRequest) {
    let run = host
        .start_run(&e2e::caller(), old, &Default::default(), key, None)
        .await
        .unwrap()
        .run_id;
    let request = ExtensionRequest {
        expected_fingerprint: old,
        composed_fingerprint: new,
        inputs: Default::default(),
        close_wait: Some(CloseWait {
            wait_id: window(host, &run).await,
            value: Value::Bool(true),
            idempotency_key: format!("close-{key}"),
        }),
    };
    (run, request)
}

#[actix::test]
async fn warm_extension_needs_management_but_its_accepted_receipt_is_local() {
    let root = Root::new("extension");
    let data = root.data("data").await;
    let local = root.local("owner", &data).await;
    let (compiler, registry) = support::native_compiler();
    let catalogs = support::catalogs();
    let old = compiler.compile_source(PLANNING, &catalogs).unwrap();
    let added = compiler.compile_source(ADDED, &catalogs).unwrap();
    let new = compiler
        .join_graphs(
            &old.canonical_document,
            &added.canonical_document,
            &join(),
            &catalogs,
        )
        .unwrap();
    let host = Arc::new(
        Runtime::new(
            local.clone(),
            Arc::new(registry),
            Arc::new(e2e::Policy),
            Default::default(),
        )
        .unwrap()
        .with_clock(Arc::new(FixedTime))
        .with_data_store(data.clone())
        .unwrap(),
    );
    let caller = e2e::caller();
    for graph in [&old, &new] {
        host.register_graph(&caller, &graph.executable_bytes, &[])
            .await
            .unwrap();
    }
    let engine = ExecutionEngine::launch(host.clone(), Default::default()).unwrap();
    let (first, a) = proposal(&host, old.fingerprint, new.fingerprint, "first").await;
    let (second, b) = proposal(&host, old.fingerprint, new.fingerprint, "second").await;
    let accepted = host
        .extend_run(&caller, &first, &a, "install")
        .await
        .unwrap();
    data.close().await.unwrap();
    assert_eq!(
        host.extend_run(&caller, &first, &a, "install")
            .await
            .unwrap(),
        accepted
    );
    assert!(matches!(
        host.extend_run(&caller, &second, &b, "install").await,
        Err(htlk::runtime::RuntimeError::Storage(StoreError::Closed))
    ));
    assert_eq!(
        local.run_header(&second).await.unwrap().fingerprint,
        old.fingerprint
    );
    assert_eq!(window(&host, &second).await, b.close_wait.unwrap().wait_id);
    let view = e2e::terminal(&host, &first).await;
    assert_eq!(e2e::output(&host, &view, "value").await, Value::Bool(true));
    engine.shutdown_and_confirm().await;
    e2e::assert_replay(&local, &first).await;
    local.close().await.unwrap();
}
