use super::*;
use crate::execution::processing::{ProcessingBudget, ProcessingGrant};
use crate::mcp::{McpCancellation, McpFuture};
use std::sync::atomic::{AtomicUsize, Ordering};

struct SplitPublication(AtomicUsize);

impl ProcessingBudget for SplitPublication {
    fn split_local_publication(&self) -> bool {
        true
    }

    fn reserve<'a>(&'a self, _: &'a RunLease) -> McpFuture<'a, Option<ProcessingGrant>> {
        assert_eq!(self.0.fetch_add(1, Ordering::SeqCst), 0);
        Box::pin(async {
            Ok(Some(ProcessingGrant {
                id: 1,
                allowance: Duration::from_secs(10),
            }))
        })
    }

    fn settle<'a>(
        &'a self,
        _: &'a RunLease,
        grant: ProcessingGrant,
        _: Duration,
    ) -> McpFuture<'a, ()> {
        assert_eq!(grant.id, 1);
        assert_eq!(self.0.fetch_add(1, Ordering::SeqCst), 1);
        Box::pin(async { Ok(()) })
    }
}

use htlk_executable::{EdgeDestination as D, EdgeSource as S, ScalarLiteral};

fn id(name: &str) -> Identifier {
    name.parse().unwrap()
}

fn body(enabled: bool, limits: &Limits) -> Scope {
    let boolean = |b| Expression::literal(ScalarLiteral::Boolean(b));
    let mut node = NodeFields::new(id("set"), Operation::Eval(boolean(true)));
    node.outputs = ports("value", BuiltinType::Boolean);
    let next = Edge::new(
        id("advance"),
        S::Output {
            node: id("set"),
            port: id("value"),
        },
        D::Next(id("state")),
    );
    Scope::new(
        ScopeFields {
            inputs: ports("request", BuiltinType::Boolean),
            carried: ports("state", BuiltinType::Boolean),
            outputs: ports("result", BuiltinType::Boolean),
            nodes: vec![Node::new(node, limits).unwrap()],
            edges: vec![
                next.with_guard(boolean(enabled)),
                Edge::new(
                    id("result"),
                    S::Carried(id("state")),
                    D::Output(id("result")),
                ),
            ],
            ..Default::default()
        },
        limits,
    )
    .unwrap()
}

fn wrapper(name: &str, operation: Operation, limits: &Limits) -> Scope {
    with_request(name, operation, BuiltinType::Boolean, limits)
}

fn with_request(name: &str, operation: Operation, request: BuiltinType, limits: &Limits) -> Scope {
    let mut node = NodeFields::new(id(name), operation);
    node.inputs = ports("request", request);
    node.outputs = ports("result", BuiltinType::Boolean);
    Scope::new(
        ScopeFields {
            inputs: node.inputs.clone(),
            outputs: node.outputs.clone(),
            nodes: vec![Node::new(node, limits).unwrap()],
            edges: vec![
                Edge::new(
                    id("start"),
                    S::Input(id("request")),
                    D::Input {
                        node: id(name),
                        port: id("request"),
                    },
                ),
                Edge::new(
                    id("end"),
                    S::Output {
                        node: id(name),
                        port: id("result"),
                    },
                    D::Output(id("result")),
                ),
            ],
            ..Default::default()
        },
        limits,
    )
    .unwrap()
}

pub(in crate::execution) async fn nested_wait() -> (Arc<Runtime>, RunLease, ScopeState) {
    let limits = &Limits::default();
    let review = review_scope(limits);
    let root = with_request(
        "parent",
        Operation::Scope(review.digest(limits).unwrap()),
        BuiltinType::Json,
        limits,
    );
    let (runtime, context, lease) = start_graph(root, vec![review], Value::Null, 65536).await;
    let (runtime, _, lease, _) = wait_for_review(runtime, context, lease).await;
    let root = root_state(&runtime, &lease).await;
    let parent = InvocationId::new(root.id, &id("parent"), limits).unwrap();
    let child = ScopeInstanceId::child(parent, limits).unwrap();
    let scope = scope_state(&runtime, &lease, Some(child)).await;
    (runtime, lease, scope)
}

async fn nested_graph(
    seed: bool,
    enabled: bool,
    max_iterations: u64,
) -> (Arc<Runtime>, HostContext, RunLease) {
    let limits = &Limits::default();
    let body = body(enabled, limits);
    let until = Expression::new(
        ExpressionKind::Ref {
            source: ValueReference::Carried(id("state")),
            path: vec![],
        },
        limits,
    )
    .unwrap();
    let repeat = wrapper(
        "repeat",
        Operation::Loop {
            body: body.digest(limits).unwrap(),
            initializers: vec![(id("state"), id("request"))],
            until,
            max_iterations,
        },
        limits,
    );
    let root = wrapper(
        "child",
        Operation::Scope(repeat.digest(limits).unwrap()),
        limits,
    );
    start_graph(root, vec![repeat, body], Value::Bool(seed), 65536).await
}

async fn nested(
    seed: bool,
    enabled: bool,
    max_iterations: u64,
    batch: usize,
) -> (Arc<Runtime>, HostContext, RunLease) {
    let (runtime, context, lease) = nested_graph(seed, enabled, max_iterations).await;
    for _ in 0..80 {
        match tick(runtime.clone(), lease.clone(), batch).await.unwrap() {
            Progress::Changed => (),
            Progress::Terminal => {
                assert_replay(&runtime, &lease).await;
                return (runtime, context, lease);
            },
            _ => panic!("pure nested scope stalled"),
        }
    }
    panic!("bounded loop did not terminate")
}

#[actix::test]
async fn a_fresh_batch_can_start_at_an_already_visible_iteration_close() {
    for limit in [1, 2] {
        let (runtime, context, lease) = nested_graph(false, true, 2).await;
        let set = working::WorkingSet::new(crate::execution::WorkingLimits::default());
        working::WORKING
            .scope(Some(set).into(), async {
                tick(runtime.clone(), lease.clone(), 64).await.unwrap();
                let before = runtime.inspect_run(&context, lease.run_id()).await.unwrap();
                let iteration = before
                    .scopes
                    .iter()
                    .find(|s| s.iteration == Some(0))
                    .unwrap();
                assert_eq!(iteration.status, "active");
                tick(runtime.clone(), lease.clone(), limit).await.unwrap();
                let after = runtime.inspect_run(&context, lease.run_id()).await.unwrap();
                let same = after
                    .scopes
                    .iter()
                    .find(|s| s.scope_instance_id == iteration.scope_instance_id)
                    .unwrap();
                assert_eq!(
                    same.status,
                    if limit == 2 {
                        "succeeded"
                    } else {
                        "active"
                    }
                );
                assert_eq!(after.header.sequence - before.header.sequence, limit as i64);
                assert_eq!(before.scopes.len(), after.scopes.len());
                assert_replay(&runtime, &lease).await;
            })
            .await;
    }
}

#[actix::test]
async fn nested_scheduling_crosses_child_and_iteration_boundaries_with_replay() {
    let limits = crate::execution::WorkingLimits::default();
    let set = working::WorkingSet::new(limits);
    let result = working::WORKING
        .scope(Some(set).into(), nested(false, true, 2, 64))
        .await;
    let (runtime, context, lease) = result;
    let view = runtime.inspect_run(&context, lease.run_id()).await.unwrap();
    assert_eq!(view.header.status, RunStatus::Succeeded);
    let output = entry(field(view.outputs.as_ref().unwrap(), "result").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        runtime.read_artifact(&context, output).await.unwrap().value,
        Value::Bool(true)
    );
    assert_scope_visibility(&runtime, &lease, view.scopes.len()).await;
}

async fn assert_scope_visibility(runtime: &Runtime, lease: &RunLease, scopes: usize) {
    let pin = runtime
        .store
        .open_inspection_snapshot(lease.run_id(), None)
        .await
        .unwrap();
    assert!(pin.position().number() < 12, "{:?}", pin.position());
    let mut active = std::collections::BTreeSet::new();
    let mut instantiated_on_open = false;
    let mut settled = 0;
    let mut cursor = 0;
    loop {
        let changes = runtime
            .store
            .inspection_changes(
                cursor,
                Some(pin.position()),
                runtime.store.config().max_page_size,
            )
            .await
            .unwrap();
        if changes.is_empty() {
            break;
        }
        for change in changes {
            cursor = change.cursor;
            let Some(key) = change.key.filter(|key| key.family == RecordFamily::Scope) else {
                continue;
            };
            let snapshot = runtime
                .store
                .open_inspection_snapshot(lease.run_id(), Some(&change.position))
                .await
                .unwrap();
            let record = runtime
                .store
                .inspection_record(&snapshot, &key)
                .await
                .unwrap();
            if record.final_record {
                assert!(
                    active.remove(&key.id),
                    "scope closed without a visible opening"
                );
                settled += 1;
            } else if string(&record.payload, "status").unwrap() == "active"
                && active.insert(key.id)
            {
                instantiated_on_open |= map(&record.payload).unwrap().get("children_instantiated")
                    == Some(&Value::Bool(true));
            }
        }
    }
    assert_eq!(settled, scopes);
    assert!(instantiated_on_open);
    assert!(active.is_empty());
}

#[actix::test]
async fn loop_opens_distinct_iterations_and_publishes_only_the_last_carried_value() {
    for (seed, count, batch) in [(true, 1, 1), (false, 2, 1), (true, 1, 64), (false, 2, 64)] {
        let (runtime, context, lease) = nested(seed, true, 2, batch).await;
        let view = runtime.inspect_run(&context, lease.run_id()).await.unwrap();
        assert_eq!(view.header.status, RunStatus::Succeeded);
        assert_eq!(view.scopes.len(), count + 2);
        let mut iterations = vec![];
        for scope in &view.scopes {
            assert_eq!(scope.deadline_ms, Some(2000));
            if let Some(index) = scope.iteration {
                iterations.push(index);
            }
        }
        iterations.sort();
        assert_eq!(iterations, (0..count as u64).collect::<Vec<_>>());
        let result = entry(field(view.outputs.as_ref().unwrap(), "result").unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            runtime.read_artifact(&context, result).await.unwrap().value,
            Value::Bool(true)
        );
    }
}

#[actix::test]
async fn exhausted_and_missing_next_loops_never_publish_proposed_outputs() {
    for (seed, enabled, batch) in [
        (false, true, 1),
        (true, false, 1),
        (false, true, 64),
        (true, false, 64),
    ] {
        let (runtime, context, lease) = nested(seed, enabled, 1, batch).await;
        let view = runtime.inspect_run(&context, lease.run_id()).await.unwrap();
        assert_eq!(view.header.status, RunStatus::Failed);
        assert_eq!(view.scopes.len(), 3);
        assert!(view.outputs.is_none());
        let body = view.scopes.iter().find(|s| s.iteration == Some(0)).unwrap();
        if enabled {
            assert!(body.failure.is_none());
            let repeat = runtime
                .inspect_node(&context, lease.run_id(), body.parent_invocation.unwrap())
                .await
                .unwrap();
            assert_eq!(repeat.failure.unwrap().code(), FailureCode::LoopLimit);
        } else {
            assert_eq!(
                body.failure.as_ref().unwrap().code(),
                FailureCode::OutputMissing
            );
        }
    }
}

#[actix::test]
async fn split_local_grant_preserves_visibility_and_total_step_limit() {
    let (runtime, _, lease) = nested_graph(false, true, 2).await;
    let meter = Arc::new(SplitPublication(AtomicUsize::new(0)));
    let runtime = Arc::new(
        Arc::into_inner(runtime)
            .unwrap()
            .with_processing_budget(meter.clone()),
    );
    let pin = || runtime.store.open_inspection_snapshot(lease.run_id(), None);
    let before = pin().await.unwrap().position().number();
    let start = runtime
        .store
        .run_header(lease.run_id())
        .await
        .unwrap()
        .sequence;
    let set = working::WorkingSet::new(crate::execution::WorkingLimits::default());
    let run = processing::drive(
        runtime.clone(),
        lease.clone(),
        false,
        64,
        Arc::new(McpCancellation::new()),
    );
    let result = working::WORKING.scope(Some(set).into(), run).await.unwrap();
    assert!(matches!(result, Progress::Changed));
    let end = runtime
        .store
        .run_header(lease.run_id())
        .await
        .unwrap()
        .sequence;
    assert!((2..=64).contains(&(end - start)));
    let after = pin().await.unwrap().position().number();
    assert!(
        (2..=4).contains(&(after - before)),
        "{before} -> {after}, {start} -> {end}"
    );
    assert_eq!(meter.0.load(Ordering::SeqCst), 2);
}
