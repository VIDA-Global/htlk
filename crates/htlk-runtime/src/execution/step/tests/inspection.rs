use super::*;

#[actix::test]
async fn a_skipped_producer_and_a_failed_precondition_leave_distinct_consumer_evidence() {
    let limits = &Limits::default();
    for enabled in [false, true] {
        let mut fields = review_scope(limits).fields().clone();
        let (mut review, _) = review_nodes(limits);
        review.guard = Expression::literal(ScalarLiteral::Boolean(enabled));
        review.preconditions = Expression::literal(ScalarLiteral::Boolean(false));
        let producer = fields
            .nodes
            .iter_mut()
            .find(|n| n.id().as_str() == "review")
            .unwrap();
        *producer = Node::new(review, limits).unwrap();
        let (runtime, context, lease) =
            start_scope(Scope::new(fields, limits).unwrap(), 65536).await;
        for _ in 0..24 {
            match tick(runtime.clone(), lease.clone(), 1).await.unwrap() {
                Progress::Changed => (),
                Progress::Terminal => break,
                _ => panic!("inactive review opened a wait"),
            }
        }
        let run = lease.run_id();
        let view = runtime.inspect_run(&context, run).await.unwrap();
        assert_eq!(view.header.status, RunStatus::Failed);
        let outcome = runtime.inspect_outcome(&context, run).await.unwrap();
        assert!(outcome.outputs.is_none());
        assert_eq!(
            outcome.failure.unwrap().code(),
            view.failure.as_ref().unwrap().code()
        );
        assert!(view.waits.is_empty());
        assert!(view.outputs.is_none());
        let inspect = async |name: &str| {
            let id =
                InvocationId::new(view.header.root_scope, &name.parse().unwrap(), limits).unwrap();
            runtime.inspect_node(&context, run, id).await.unwrap()
        };
        let review = inspect("review").await;
        let consumer = inspect("consume").await;
        assert!(review.waits.is_empty());
        assert_eq!(consumer.bindings.len(), 1);
        let decision = &consumer.bindings[0].decision;
        if enabled {
            assert_eq!(review.failure.unwrap().code(), FailureCode::Preconditions);
            assert_eq!(consumer.failure.unwrap().code(), FailureCode::Dependency);
            assert_eq!(string(decision, "state").unwrap(), "failed");
            assert_eq!(
                string(&review.bindings[0].decision, "selected_edge").unwrap(),
                "request"
            );
        } else {
            assert_eq!(review.status, "skipped");
            assert!(review.bindings.is_empty());
            assert_eq!(consumer.status, "skipped");
            assert_eq!(string(decision, "state").unwrap(), "absent");
            assert_eq!(string(decision, "selected_edge").unwrap(), "answer");
        }
        assert_replay(&runtime, &lease).await;
    }
}

#[test]
fn blocked_observation_expires_at_wake_or_on_a_new_journal_sequence() {
    actix::System::new().block_on(check_blocked_observation());
}

async fn check_blocked_observation() {
    let (runtime, context, lease, wait) = waiting_run().await;
    let run = lease.run_id();
    let header = runtime.store.run_header(run).await.unwrap();
    let now = header.last_time_ms.max(1000);
    let seq = header.sequence;
    for (sequence, wake, blocked) in [
        (seq, now, false),
        (seq - 1, now + 1, false),
        (seq, now + 1, true),
    ] {
        runtime
            .quiescent
            .lock()
            .unwrap()
            .insert(run.clone(), (sequence, wake));
        let view = runtime.inspect_run(&context, run).await.unwrap();
        assert_eq!(view.header, header);
        assert_eq!(view.blocked, blocked);
        assert!(view.outputs.is_none());
        assert_eq!(view.waits.len(), 1);
        assert_eq!(view.waits[0].wait_id, wait);
    }
    accept_reply(&runtime, &context, &lease, wait).await;
    let advanced = runtime.inspect_run(&context, run).await.unwrap();
    assert!(advanced.header.sequence > seq);
    assert!(!advanced.blocked);
    assert!(advanced.waits.is_empty());
    assert!(advanced.outputs.is_none());
}

#[test]
fn completed_review_retains_node_history_but_only_publishes_committed_root_outputs() {
    actix::System::new().block_on(check_completed_review());
}

async fn check_completed_review() {
    let (runtime, context, lease, wait) = waiting_run().await;
    let run = lease.run_id();
    let before = runtime.inspect_run(&context, run).await.unwrap();
    let review = before.waits[0].invocation_id;
    let node = runtime.inspect_node(&context, run, review).await.unwrap();
    assert_eq!(node.local_id, "review");
    assert_eq!(node.scope_instance_id, before.header.root_scope);
    assert_eq!(node.waits[0].state, "open");
    assert_eq!(node.waits[0].topic, "review");
    assert!(node.outputs.is_none());
    assert!(node.input_manifest.is_some());
    accept_reply(&runtime, &context, &lease, wait).await;
    assert_completed_reply(runtime.clone(), context.clone(), lease.clone(), wait).await;
    let after = runtime.inspect_run(&context, run).await.unwrap();
    assert_eq!(after.header.status, RunStatus::Succeeded);
    assert!(after.waits.is_empty());
    assert!(!after.blocked);
    assert_eq!(after.scopes.len(), 1);
    let output = field(after.outputs.as_ref().unwrap(), "result").unwrap();
    let artifact = entry(output).unwrap().unwrap();
    assert_eq!(
        runtime
            .read_artifact(&context, artifact)
            .await
            .unwrap()
            .value,
        Value::Bool(false)
    );
    let closed = runtime.inspect_node(&context, run, review).await.unwrap();
    assert_eq!(closed.definition_digest, node.definition_digest);
    assert_eq!(closed.input_hash, node.input_hash);
    assert_eq!(closed.waits.len(), 1);
    assert_eq!(closed.waits[0].wait_id, wait);
    assert_eq!(closed.waits[0].state, "accepted");
    assert_eq!(closed.bindings.len(), 1);
    assert!(!closed.guards.is_empty());
    assert!(after.guards.len() > closed.guards.len());
    assert!(after.bindings.len() > closed.bindings.len());
    let consume = InvocationId::new(
        after.header.root_scope,
        &"consume".parse().unwrap(),
        &runtime.config.limits,
    )
    .unwrap();
    let consumer = runtime.inspect_node(&context, run, consume).await.unwrap();
    assert!(consumer.waits.is_empty());
    assert_eq!(consumer.bindings.len(), 1);
    assert_ne!(consumer.bindings[0].id, closed.bindings[0].id);
}
