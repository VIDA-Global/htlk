use super::super::schedule::Tick;
use super::*;

fn index(scope: &ScopeState, name: &str) -> usize {
    scope
        .definition
        .fields()
        .nodes
        .iter()
        .position(|node| node.id().as_str() == name)
        .unwrap()
}

#[actix::test]
async fn blocked_consumers_and_due_waits_never_publish_speculative_progress() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let header = || runtime.store.run_header(lease.run_id());
    let before = header().await.unwrap();
    let mut reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: before.sequence,
        pure_batch_steps: 8,
    };
    for name in ["consume", "review"] {
        assert_eq!(
            reducer
                .batch_local(&scope, index(&scope, name))
                .await
                .unwrap(),
            Some(false)
        );
    }
    reducer.now = 1500;
    assert_eq!(
        reducer
            .batch_local(&scope, index(&scope, "review"))
            .await
            .unwrap(),
        Some(false)
    );
    assert_eq!(header().await.unwrap(), before);
    assert_eq!(root_state(&runtime, &lease).await.nodes, scope.nodes);
}

fn large_output() -> Scope {
    let limits = &Limits::default();
    let mut fields = ScopeFields {
        inputs: ports("request", BuiltinType::Json),
        ..Default::default()
    };
    let mut node = NodeFields::new(
        "review".parse().unwrap(),
        Operation::Eval(Expression::literal(ScalarLiteral::String(
            "x".repeat(1024 * 1024),
        ))),
    );
    node.outputs = ports("value", BuiltinType::String);
    fields.nodes = vec![Node::new(node, limits).unwrap()];
    fields.outputs = ports("result", BuiltinType::String);
    fields.edges = vec![Edge::new(
        "result".parse().unwrap(),
        EdgeSource::Output {
            node: "review".parse().unwrap(),
            port: "value".parse().unwrap(),
        },
        EdgeDestination::Output("result".parse().unwrap()),
    )];
    Scope::new(fields, limits).unwrap()
}

#[actix::test]
async fn oversized_output_falls_back_to_one_decision_without_publishing_the_draft() {
    let (runtime, _, lease) = start_scope(large_output(), 8 * 1024 * 1024).await;
    assert!(matches!(
        tick(runtime.clone(), lease.clone(), 1).await.unwrap(),
        Progress::Changed
    ));
    let header = || runtime.store.run_header(lease.run_id());
    let before = header().await.unwrap();
    let scope = root_state(&runtime, &lease).await;
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: before.sequence,
        pure_batch_steps: 8,
    };
    assert_eq!(
        reducer
            .batch_local(&scope, index(&scope, "review"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(header().await.unwrap(), before);
    assert_eq!(root_state(&runtime, &lease).await.nodes, scope.nodes);
    assert!(matches!(
        tick(runtime.clone(), lease.clone(), 8).await.unwrap(),
        Progress::Changed
    ));
    assert_eq!(header().await.unwrap().sequence, before.sequence + 1);
    for _ in 0..10 {
        if matches!(
            tick(runtime.clone(), lease.clone(), 8).await.unwrap(),
            Progress::Terminal
        ) {
            break;
        }
    }
    assert_eq!(header().await.unwrap().status, RunStatus::Succeeded);
    assert_replay(&runtime, &lease).await;
}
