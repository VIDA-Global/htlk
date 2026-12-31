use super::super::schedule::Tick;
use super::*;

#[actix::test]
async fn cold_inputs_and_existing_guards_stop_a_private_slice_before_another_commit() {
    let (runtime, context, lease, _) = waiting_run().await;
    let records = |family| crate::execution::control::all(&runtime, &lease, family);
    let guard = records(RecordFamily::Guard).await.unwrap().remove(0).key;
    let artifact = records(RecordFamily::Artifact).await.unwrap()[0]
        .key
        .id
        .parse()
        .unwrap();
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let write = || insert(RecordFamily::Usage, "test", Value::Integer(1), false);
    for input in [false, true] {
        let draft = PureDraft {
            max_bytes: 65536,
            guards: [guard.id.clone()].into(),
            ..Default::default()
        };
        PURE_DRAFT
            .scope(draft.into(), async {
                let reader = runtime.artifact_reader();
                assert!(selected(&reader, &context, artifact).is_none());
                assert_eq!(
                    scheduling_record(&runtime, &lease, &guard)
                        .await
                        .unwrap()
                        .key,
                    guard
                );
                commit(&runtime, &lease, "first".into(), vec![write()], None)
                    .await
                    .unwrap();
                if input {
                    let resolver = crate::execution::artifacts::WorkerArtifactResolver::new(
                        reader,
                        context.clone(),
                    );
                    assert!(resolver.read_on_worker(artifact).is_err());
                } else {
                    assert!(matches!(
                        scheduling_record(&runtime, &lease, &guard).await,
                        Err(StoreError::Conflict)
                    ));
                }
                assert!(matches!(
                    commit(&runtime, &lease, "second".into(), vec![], None).await,
                    Err(RuntimeError::Storage(StoreError::Conflict))
                ));
                assert_eq!(PURE_DRAFT.with(|d| d.borrow().steps.len()), 1);
            })
            .await;
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            before
        );
    }
}

#[actix::test]
async fn selected_inputs_consume_the_draft_budget_and_recheck_integrity_on_reuse() {
    let (runtime, context, lease, _) = waiting_run().await;
    let id = crate::execution::control::all(&runtime, &lease, RecordFamily::Artifact)
        .await
        .unwrap()[0]
        .key
        .id
        .parse()
        .unwrap();
    let value = selected_value(&runtime, &context, id).await.unwrap();
    let root = runtime
        .store
        .run_header(lease.run_id())
        .await
        .unwrap()
        .root_scope;
    let limits = &runtime.config.limits;
    let mut draft = PureDraft {
        root: Some(root),
        max_bytes: 65536,
        ..Default::default()
    };
    draft.retain_input(&value, limits);
    let charged = draft.bytes;
    assert!(charged >= cbor::encode(&value.value, limits).unwrap().len());
    assert!(draft.charge(65537 - charged).is_err());
    for (root, budget) in [(None, 65536), (Some(root), charged - 1)] {
        let mut small = PureDraft {
            root,
            max_bytes: budget,
            ..Default::default()
        };
        small.retain_input(&value, limits);
        assert_eq!(small.bytes, 0);
        assert!(small.inputs.is_empty());
    }
    let mut exact = PureDraft {
        root: Some(root),
        max_bytes: charged,
        ..Default::default()
    };
    exact.retain_input(&value, limits);
    runtime.store.clone().close().await.unwrap();
    PURE_DRAFT
        .scope(exact.into(), async {
            assert_eq!(
                selected_value(&runtime, &context, id).await.unwrap().value,
                value.value
            );
            PURE_DRAFT.with(|d| d.borrow_mut().inputs.get_mut(&id).unwrap().1.clear());
            assert!(
                selected(&runtime.artifact_reader(), &context, id)
                    .unwrap()
                    .is_err()
            );
        })
        .await;
}

#[actix::test]
async fn expired_scope_and_unaffordable_guard_index_leave_the_run_unchanged() {
    let (mut runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let deadline = number(&scope.record.payload, "deadline_ms").unwrap();
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: deadline,
        sequence: before.sequence,
        root: before.root_scope,
        pure_batch_steps: 8,
    };
    assert!(matches!(
        reducer.batch_local(&scope, 0).await,
        Err(RuntimeError::Storage(StoreError::Deadline(
            FailureCode::Timeout
        )))
    ));
    let (guards, charged) = runtime
        .store
        .guard_keys(lease.run_id(), 65536)
        .await
        .unwrap()
        .unwrap();
    let size = guards.iter().map(|g| g.len() + 96).sum::<usize>();
    assert!(size > 0);
    assert_eq!(charged, size);
    assert!(
        runtime
            .store
            .guard_keys(lease.run_id(), size)
            .await
            .unwrap()
            .is_some()
    );
    Arc::get_mut(&mut runtime)
        .unwrap()
        .tuning
        .max_guard_index_bytes = size - 1;
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: deadline,
        sequence: before.sequence,
        root: before.root_scope,
        pure_batch_steps: 8,
    };
    assert_eq!(reducer.batch_local(&scope, 0).await.unwrap(), None);
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        before
    );
}

#[actix::test]
async fn private_finality_and_revision_conflicts_discard_the_proposal() {
    let (runtime, _, lease) = start_scope(chain(), 65536).await;
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    for (closed, expected) in [(false, None), (false, Some(2)), (true, Some(1))] {
        let draft = PureDraft {
            max_bytes: 65536,
            ..Default::default()
        };
        PURE_DRAFT
            .scope(draft.into(), async {
                let mut write = insert(RecordFamily::Usage, "account", Value::Integer(1), closed);
                commit(&runtime, &lease, "one".into(), vec![write.clone()], None)
                    .await
                    .unwrap();
                write.expected_revision = expected;
                write.payload = Value::Integer(2);
                assert!(matches!(
                    commit(&runtime, &lease, "two".into(), vec![write.clone()], None).await,
                    Err(RuntimeError::Storage(StoreError::Conflict))
                ));
                let private = scheduling_record(&runtime, &lease, &write.key)
                    .await
                    .unwrap();
                assert_eq!((private.payload, private.revision), (Value::Integer(1), 1));
            })
            .await;
    }
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        before
    );
}

#[actix::test]
async fn stopped_workers_and_metered_grants_cannot_publish_a_speculative_slice() {
    let (runtime, _, lease) = start_scope(chain(), 65536).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let scope = root_state(&runtime, &lease).await;
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: before.sequence,
        root: before.root_scope,
        pure_batch_steps: 8,
    };
    let stop = Arc::new(crate::mcp::McpCancellation::new());
    stop.cancel();
    let result = processing::STOP
        .scope(stop, reducer.batch_local(&scope, 0))
        .await;
    assert!(matches!(
        result,
        Err(RuntimeError::Storage(StoreError::Fenced))
    ));
    let end = std::time::Instant::now() + Duration::from_secs(10);
    assert_eq!(
        processing::DEADLINE
            .scope(end, reducer.batch_local(&scope, 0))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        before
    );
}

fn chain() -> Scope {
    let limits = &Limits::default();
    let mut fields = review_scope(limits).fields().clone();
    let mut producer = NodeFields::new(
        "review".parse().unwrap(),
        Operation::Eval(Expression::literal(ScalarLiteral::Boolean(true))),
    );
    producer.outputs = ports("value", BuiltinType::Boolean);
    let index = fields
        .nodes
        .iter()
        .position(|n| n.id().as_str() == "review")
        .unwrap();
    fields.nodes[index] = Node::new(producer, limits).unwrap();
    fields
        .edges
        .retain(|edge| !matches!(edge.source(), EdgeSource::Input(_)));
    Scope::new(fields, limits).unwrap()
}

#[actix::test]
async fn producer_and_dependent_eval_finish_without_storage_or_public_visibility() {
    let (runtime, _, lease) = start_scope(chain(), 65536).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let scope = root_state(&runtime, &lease).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    runtime.store.clone().close().await.unwrap();
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: header.sequence,
        root: header.root_scope,
        pure_batch_steps: 8,
    };
    let draft = PureDraft {
        observed: 1000,
        max_bytes: 65536,
        ..Default::default()
    };
    let mut plan =
        std::pin::pin!(PURE_DRAFT.scope(draft.into(), Box::pin(reducer.plan(&scope, 0))));
    plan.as_mut().await.unwrap();
    let draft = plan.as_mut().take_value().unwrap().into_inner();
    assert_eq!(draft.blobs.len(), 2);
    let first = draft.blobs[0].metadata().artifact_id();
    let second = &draft.blobs[1];
    assert_eq!(second.metadata().input_artifact_ids(), &[first]);
    assert_eq!(
        second
            .metadata()
            .verify_value(second.bytes(), &runtime.config.limits)
            .unwrap(),
        Value::Bool(true)
    );
    assert!(scope.nodes.values().all(|record| !record.final_record));
    assert!(
        scope
            .nodes
            .values()
            .all(|record| draft.record(&record.key).unwrap().final_record)
    );
}

#[actix::test]
async fn zero_time_slice_yields_after_one_decision_even_for_a_resident_chain() {
    let (mut runtime, _, lease) = start_scope(chain(), 65536).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    Arc::get_mut(&mut runtime).unwrap().tuning.batch_slice = Duration::ZERO;
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    tick(runtime.clone(), lease.clone(), 7).await.unwrap();
    let after = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert_eq!(after.sequence, before.sequence + 1);
    assert_replay(&runtime, &lease).await;
}

#[actix::test]
async fn dependent_outputs_share_one_physical_position_and_replay_individually() {
    let (runtime, _, lease) = start_scope(chain(), 65536).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    let writes = runtime.store.write_metrics().operations;
    tick(runtime.clone(), lease.clone(), 7).await.unwrap();
    assert_eq!(runtime.store.write_metrics().operations, writes + 1);
    let scope = root_state(&runtime, &lease).await;
    assert!(scope.nodes.values().all(|record| record.final_record));
    let after = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert_eq!(after.sequence, before.sequence + 7);
    assert_replay(&runtime, &lease).await;
}

fn echo() -> Scope {
    let limits = Limits::default();
    let mut fields = review_scope(&limits).fields().clone();
    let (mut node, _) = review_nodes(&limits);
    node.operation = Operation::Eval(
        Expression::new(
            ExpressionKind::Ref {
                source: ValueReference::Input("request".parse().unwrap()),
                path: vec![],
            },
            &limits,
        )
        .unwrap(),
    );
    node.outputs = ports("value", BuiltinType::Json);
    fields.outputs = ports("result", BuiltinType::Json);
    fields.nodes = vec![Node::new(node, &limits).unwrap()];
    fields
        .edges
        .retain(|edge| matches!(edge.source(), EdgeSource::Input(_)));
    fields.edges.push(Edge::new(
        "result".parse().unwrap(),
        EdgeSource::Output {
            node: "review".parse().unwrap(),
            port: "value".parse().unwrap(),
        },
        EdgeDestination::Output("result".parse().unwrap()),
    ));
    Scope::new(fields, &limits).unwrap()
}

#[actix::test]
async fn cold_input_splits_two_publications_with_the_same_logical_history_as_single_steps() {
    for (steps, expected) in [(1, 7), (8, 2)] {
        let (rt, _, lease) = start_graph(echo(), vec![], Value::Integer(73), 65536).await;
        let run = lease.run_id();
        let position = || rt.store.inspection_position();
        let before = position().await.unwrap().number();
        for _ in 0..expected {
            tick(rt.clone(), lease.clone(), steps).await.unwrap();
        }
        let header = rt.store.run_header(run).await.unwrap();
        assert_eq!(header.status, RunStatus::Succeeded);
        assert_eq!(header.sequence, 10);
        assert_eq!(position().await.unwrap().number() - before, expected);
        assert_replay(&rt, &lease).await;
    }
}

#[actix::test]
async fn resident_guard_and_admission_do_not_need_a_live_connection() {
    let (runtime, _, lease) = start_scope(large_output(), 8 * 1024 * 1024).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let scope = root_state(&runtime, &lease).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let (guards, _) = runtime
        .store
        .guard_keys(lease.run_id(), 4096)
        .await
        .unwrap()
        .unwrap();
    runtime.store.clone().close().await.unwrap();
    let reducer = Tick {
        runtime: &runtime,
        lease: &lease,
        now: 1000,
        sequence: header.sequence,
        root: header.root_scope,
        pure_batch_steps: 2,
    };
    let draft = PureDraft {
        observed: 1000,
        guards,
        max_bytes: 8192,
        ..Default::default()
    };
    let mut plan =
        std::pin::pin!(PURE_DRAFT.scope(draft.into(), Box::pin(reducer.plan(&scope, 0))));
    plan.as_mut().await.unwrap();
    let draft = plan.as_mut().take_value().unwrap().into_inner();
    assert_eq!(draft.steps.len(), 2);
    assert_eq!(draft.steps[0].writes[0].key.family, RecordFamily::Guard);
    let node = scope.nodes.values().next().unwrap();
    assert!(
        InvocationCheckpoint::parse(node, &runtime.config.limits)
            .unwrap()
            .is_pending()
    );
    let staged = draft.record(&node.key).unwrap();
    assert_eq!(string(&staged.payload, "status").unwrap(), "active");
    assert_eq!(staged.revision, node.revision + 1);
}

#[test]
fn cumulative_draft_budget_accepts_the_last_byte_then_selects_fallback() {
    let mut draft = PureDraft {
        max_bytes: 10,
        ..Default::default()
    };
    draft.charge(8).unwrap();
    draft.charge(2).unwrap();
    assert!(!draft.oversize);
    assert!(draft.charge(1).is_err());
    assert!(draft.oversize);
}

#[test]
fn wake_hint_uses_only_live_run_scope_and_invocation_deadlines() {
    use crate::execution::control::earliest;
    use RecordFamily::{Invocation, Observation, Scope, Usage};
    let deadline = |family, at, closed| {
        let payload = object([("deadline_ms", Value::Integer(at))]).unwrap();
        insert(family, format!("item-{at}"), payload, closed)
    };
    let mut writes = vec![
        deadline(Observation, 1, false),
        deadline(Invocation, 2, true),
        deadline(Scope, 3, true),
        deadline(Usage, 4, true),
    ];
    assert_eq!(earliest(&writes), None);
    for (family, at) in [(Usage, 90), (Invocation, 70), (Scope, 50)] {
        writes.push(deadline(family, at, false));
        assert_eq!(earliest(&writes), Some(at));
    }
    writes.reverse();
    assert_eq!(earliest(&writes), Some(50));
}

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
        root: before.root_scope,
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
    let (mut runtime, _, lease) = start_scope(large_output(), 8 * 1024 * 1024).await;
    Arc::get_mut(&mut runtime).unwrap().options.max_draft_bytes = 1024 * 1024;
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
        root: before.root_scope,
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
