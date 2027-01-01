use super::*;
use crate::{EvaluationContext, EvaluationError, EvaluationMeter, execution::frame::Slot};
use htlk_executable::PathStep;

#[actix::test]
async fn warm_content_check_still_rejects_changed_stored_bytes() {
    let input = Value::Text("retained".repeat(512));
    let scope = review_scope(&Limits::default());
    let (runtime, actor, lease) = start_graph(scope, vec![], input.clone(), 65536).await;
    let artifacts = crate::execution::control::all(&runtime, &lease, RecordFamily::Artifact)
        .await
        .unwrap();
    assert_eq!(artifacts.len(), 1);
    let id = artifacts[0].key.id.parse().unwrap();
    let reader = runtime.artifact_reader();
    PURE_DRAFT
        .scope(Default::default(), async {
            for _ in 0..2 {
                assert_eq!(reader.read(&actor, id).await.unwrap().value, input);
            }
            assert_eq!(with_checks(|checks| checks.content.len()), Some(1));
            runtime
                .store
                .connection
                .call(|db| {
                    db.execute_batch(
                        "UPDATE value_blobs SET value_bytes=zeroblob(length(value_bytes))",
                    )
                })
                .await
                .unwrap();
            assert!(matches!(
                reader.read(&actor, id).await,
                Err(RuntimeError::Storage(StoreError::Corrupt))
            ));
        })
        .await;
}

#[test]
fn lazy_artifact_read_completes_at_the_tokio_cooperative_boundary() {
    use crate::execution::artifacts::WorkerArtifactResolver;
    use std::{sync::mpsc, time::Duration};
    use tokio::task::coop;

    // A Tokio timer on the worker cannot detect a blocked synchronous read.
    let (done, result) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        actix::System::new().block_on(async move {
            let (runtime, actor, lease, _) = waiting_run().await;
            let view = runtime.inspect_run(&actor, lease.run_id()).await.unwrap();
            let request = view.waits[0].request_artifact_id.unwrap();
            let expected = runtime.read_artifact(&actor, request).await.unwrap().value;
            let mut reader = WorkerArtifactResolver::new(runtime.artifact_reader(), actor);
            // End a scheduling slice exactly before the cold read.
            for _ in 0..1024 {
                if !coop::has_budget_remaining() {
                    break;
                }
                coop::consume_budget().await;
            }
            assert!(!coop::has_budget_remaining());
            let first = reader.read_on_worker(request).unwrap();
            assert_eq!(*first, expected);
            assert!(!coop::has_budget_remaining());
            assert!(Arc::ptr_eq(
                &first,
                &reader.read_on_worker(request).unwrap()
            ));
            reader.reset();
            let next = reader.read_on_worker(request).unwrap();
            assert_eq!(*next, expected);
            assert!(!Arc::ptr_eq(&first, &next));
            done.send(()).unwrap();
        });
    });
    result
        .recv_timeout(Duration::from_secs(10))
        .expect("stalled lazy read");
    worker.join().unwrap();
}

#[actix::test]
async fn an_unselected_output_cannot_shadow_an_input_or_trigger_an_artifact_read() {
    let (runtime, actor, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let mut frame = Frame::new(
        &runtime,
        actor,
        lease.run_id().clone(),
        scope.id,
        Default::default(),
    );
    let limits = &runtime.config.limits;
    let ports = ports("answer", BuiltinType::Boolean);
    let missing = htlk_executable::digest::Digest::from_bytes([77; 32]).to_string();
    let entry = object([
        ("state", Value::Text("value".into())),
        ("artifact_id", Value::Text(missing)),
    ])
    .unwrap();
    let manifest = object([("answer", entry)]).unwrap();
    let name: Identifier = "answer".parse().unwrap();
    let input = ValueReference::Input(name.clone());
    frame.bind(
        input,
        Slot::Value(Arc::new(Value::Bool(true))),
        Default::default(),
    );
    frame.bind_manifest(&manifest, &ports, true).unwrap();
    let mut meter =
        EvaluationMeter::new(&scope.executable.policy().fields().evaluator_limits, limits).unwrap();
    let output = ValueReference::ScopeOutput(name);
    assert_eq!(
        frame.resolve(&output, &[PathStep::Index(0)], &mut meter),
        Err(EvaluationError::InvalidProjection)
    );
    let site = ExpressionSite::Eval("consume".parse().unwrap());
    let evaluate = |frame: &Frame| {
        frame
            .evaluate(&scope.executable, &scope.site, &site)
            .unwrap()
            .result
    };
    assert_eq!(
        evaluate(&frame).unwrap().value,
        EvaluationValue::Present(Value::Bool(true))
    );
    frame.bind_manifest(&manifest, &ports, false).unwrap();
    assert_eq!(evaluate(&frame).unwrap_err().code(), FailureCode::Digest);
}

#[actix::test]
async fn uninstantiated_siblings_have_neither_an_outcome_nor_inherited_influence() {
    let (runtime, actor, lease, _) = waiting_run().await;
    let mut scope = root_state(&runtime, &lease).await;
    let missing: Identifier = "review".parse().unwrap();
    let present: Identifier = "consume".parse().unwrap();
    scope.nodes.remove(&missing).unwrap();
    let mut frame = Frame::new(
        &runtime,
        actor,
        lease.run_id().clone(),
        scope.id,
        Default::default(),
    );
    frame
        .siblings(
            &scope.nodes,
            &scope.definition.fields().nodes,
            scope.executable.document().fields().root_scope,
        )
        .unwrap();
    assert!(frame.outcome(&missing).is_none());
    assert!(!frame.influence.outcomes.contains_key(&missing));
    assert!(frame.outcome(&present).is_some());
    assert!(frame.influence.outcomes.contains_key(&present));
}
