//! Ordered host-reply interleavings against actual fenced SQLite transitions.
use super::*;
mod batching;
mod cancellation;
mod composite;
pub(in crate::execution) use composite::nested_wait;
mod coordination;
mod frames;
mod guards;
mod initialization;
mod inspection;
mod observations;
mod outputs;
mod replies;
mod reservations;
mod sources;
use crate::{
    Authorization, NativeRegistry, RuntimeConfig, RuntimePolicy,
    clock::CoordinatorClock,
    execution::{host, recovery},
    failure::RuntimeFailure,
    identity::{WaitId, host_request_digest},
    records::InputValue,
    store::{ReplayState, SqliteStore, StoreConfig},
};
use htlk_executable::{
    BuiltinType, CanonicalDocument, DocumentFields, Edge, EvaluatorLimits, Expression,
    ExpressionKind, NodeFields, PolicyDocument, PolicyFields, Port, ScopeFields, ValueType,
    cbor::Limits,
};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    BeforeWaitScan,
    BeforeInvocationScan,
    AfterExternalScans,
}

pub(super) struct Probe {
    stage: Stage,
    reached: Notify,
    release: Notify,
}

impl Probe {
    pub(super) async fn pause(&self, stage: Stage) {
        if self.stage == stage {
            self.reached.notify_one();
            self.release.notified().await;
        }
    }
}

struct Policy;

impl RuntimePolicy for Policy {
    fn authorize(&self, _: &HostContext, _: Authorization<'_>) -> Result<(), RuntimeFailure> {
        Ok(())
    }

    fn input_labels(
        &self,
        _: &HostContext,
        _: htlk_executable::digest::Digest,
        _: &Identifier,
        _: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }
}

struct Clock(i64);

#[tokio::test]
async fn discovery_does_not_reacquire_a_run_reparked_after_the_scan() {
    use crate::store::{Acquisition, StoreError};
    let (runtime, _, lease, _) = waiting_run().await;
    let run = lease.run_id();
    let sequence = runtime.store.run_header(run).await.unwrap().sequence;
    let parked = runtime
        .store
        .park_run(&lease, 1000, sequence, 1200, false)
        .await
        .unwrap();
    assert!(parked.is_some());
    let page = runtime.store.due_runs(1000, 1, None, vec![]).await.unwrap();
    assert!(page.runs.is_empty());
    assert_eq!(page.next_eligible, Some(1200));
    assert!(matches!(
        runtime
            .store
            .acquire_inner(run, "stale-scan".into(), 1000, 2000, Acquisition::Due)
            .await,
        Err(StoreError::Fenced)
    ));
    let page = runtime
        .store
        .due_runs(1200, 1, None, vec![run.clone()])
        .await
        .unwrap();
    assert!(page.runs.is_empty());
    assert!(page.next_eligible.is_none());
    let acquired = runtime
        .store
        .acquire_inner(run, "due".into(), 1200, 2000, Acquisition::Due)
        .await
        .unwrap();
    assert!(acquired.fence() > lease.fence());
}

impl CoordinatorClock for Clock {
    fn now_ms(&self) -> Result<i64, RuntimeFailure> {
        Ok(self.0)
    }
}

fn ports(name: &str, ty: BuiltinType) -> PortTable {
    PortTable::new(
        vec![(
            name.parse().unwrap(),
            Port::new(ValueType::builtin(ty), true),
        )],
        &Limits::default(),
    )
    .unwrap()
}

fn review_nodes(limits: &Limits) -> (NodeFields, NodeFields) {
    let mut review = NodeFields::new(
        "review".parse().unwrap(),
        Operation::Wait {
            topic: "review".into(),
            timeout_ms: 500,
        },
    );
    review.inputs = ports("request", BuiltinType::Json);
    review.outputs = ports("value", BuiltinType::Boolean);
    review.limits = ExecutionLimits::new().with_timeout_ms(500).unwrap();
    let mut consume = NodeFields::new(
        "consume".parse().unwrap(),
        Operation::Eval(
            Expression::new(
                ExpressionKind::Ref {
                    source: ValueReference::Input("answer".parse().unwrap()),
                    path: vec![],
                },
                limits,
            )
            .unwrap(),
        ),
    );
    consume.inputs = ports("answer", BuiltinType::Boolean);
    consume.outputs = ports("value", BuiltinType::Boolean);
    (review, consume)
}

fn review_scope(limits: &Limits) -> Scope {
    let (review, consume) = review_nodes(limits);
    Scope::new(
        ScopeFields {
            inputs: ports("request", BuiltinType::Json),
            outputs: ports("result", BuiltinType::Boolean),
            nodes: vec![
                Node::new(review, limits).unwrap(),
                Node::new(consume, limits).unwrap(),
            ],
            edges: vec![
                Edge::new(
                    "request".parse().unwrap(),
                    EdgeSource::Input("request".parse().unwrap()),
                    EdgeDestination::Input {
                        node: "review".parse().unwrap(),
                        port: "request".parse().unwrap(),
                    },
                ),
                Edge::new(
                    "answer".parse().unwrap(),
                    EdgeSource::Output {
                        node: "review".parse().unwrap(),
                        port: "value".parse().unwrap(),
                    },
                    EdgeDestination::Input {
                        node: "consume".parse().unwrap(),
                        port: "answer".parse().unwrap(),
                    },
                ),
                Edge::new(
                    "result".parse().unwrap(),
                    EdgeSource::Output {
                        node: "consume".parse().unwrap(),
                        port: "value".parse().unwrap(),
                    },
                    EdgeDestination::Output("result".parse().unwrap()),
                ),
            ],
            ..ScopeFields::default()
        },
        limits,
    )
    .unwrap()
}

fn test_graph(
    limits: &Limits,
    scope: Scope,
    children: Vec<Scope>,
    max_value_bytes: u64,
) -> (NativeRegistry, Vec<u8>) {
    let policy = PolicyDocument::new(
        PolicyFields {
            cost_unit: "credits".into(),
            defaults: ExecutionLimits::new()
                .with_timeout_ms(1000)
                .unwrap()
                .with_attempt_timeout_ms(100)
                .unwrap()
                .with_max_concurrency(1)
                .unwrap(),
            evaluator_limits: EvaluatorLimits {
                max_expression_depth: 64,
                max_value_bytes,
                max_collection_visits: 10000,
                max_regex_bytes: 1024,
                max_regex_compiled_bytes: 4096,
                max_output_bytes: max_value_bytes,
                max_steps: 100000.max(max_value_bytes),
            },
            maximum_scope_depth: 32,
            maximum_expanded_nodes: 1000,
        },
        limits,
    )
    .unwrap();
    let mut registry = NativeRegistry::new(limits).unwrap();
    let profile = registry.link_policy(&policy).unwrap();
    let root = scope.digest(limits).unwrap();
    let mut fields = DocumentFields::new("test.reply_race".into(), profile, root);
    fields.scopes.insert(root, scope);
    for child in children {
        fields.scopes.insert(child.digest(limits).unwrap(), child);
    }
    fields
        .documents
        .insert(policy.digest(), policy.document().clone());
    let bytes = CanonicalDocument::new(fields, limits)
        .unwrap()
        .envelope(limits)
        .unwrap()
        .encode(limits)
        .unwrap();
    (registry, bytes)
}

pub(in crate::execution) async fn waiting_run() -> (Arc<Runtime>, HostContext, RunLease, WaitId) {
    let (runtime, context, lease) = start_scope(review_scope(&Limits::default()), 65536).await;
    wait_for_review(runtime, context, lease).await
}

async fn start_scope(scope: Scope, max_value_bytes: u64) -> (Arc<Runtime>, HostContext, RunLease) {
    start_graph(scope, vec![], Value::Null, max_value_bytes).await
}

async fn start_graph(
    scope: Scope,
    children: Vec<Scope>,
    input: Value,
    max_value_bytes: u64,
) -> (Arc<Runtime>, HostContext, RunLease) {
    let limits = Limits::default();
    let (registry, bytes) = test_graph(&limits, scope, children, max_value_bytes);
    // Single-record pages exercise the complete paginated observation boundary.
    let store = SqliteStore::in_memory(StoreConfig {
        max_page_size: 1,
        ..StoreConfig::default()
    })
    .await
    .unwrap();
    let runtime = Arc::new(
        Runtime::new(
            store,
            Arc::new(registry),
            Arc::new(Policy),
            RuntimeConfig::default(),
        )
        .unwrap()
        .with_clock(Arc::new(Clock(1000))),
    );
    let context = HostContext::new("alice".into(), &limits).unwrap();
    let graph = runtime.register_graph(&context, &bytes, &[]).await.unwrap();
    let run = runtime
        .start_run(
            &context,
            graph.fingerprint,
            &BTreeMap::from([("request".parse().unwrap(), InputValue::Inline(input))]),
            "start",
            None,
        )
        .await
        .unwrap()
        .run_id;
    let lease = runtime
        .store
        .acquire(&run, "owner".into(), 1000, 10000)
        .await
        .unwrap();
    (runtime, context, lease)
}

#[tokio::test]
async fn execution_boundary_is_observable_after_commit_and_never_blocks() {
    use crate::execution::ExecutionBoundary;
    for backpressure in [false, true] {
        let (runtime, context, lease) = start_scope(review_scope(&Limits::default()), 65536).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let runtime = Arc::new(
            Arc::into_inner(runtime)
                .unwrap()
                .with_execution_boundaries(tx),
        );
        let (runtime, context, lease, wait) = wait_for_review(runtime, context, lease).await;
        let run = lease.run_id().clone();
        if !backpressure {
            assert_eq!(
                rx.try_recv().unwrap(),
                ExecutionBoundary::InputWait(run.clone())
            );
        }
        accept_reply(&runtime, &context, &lease, wait).await;
        for _ in 0..32 {
            if matches!(
                tick(runtime.clone(), lease.clone(), 1).await.unwrap(),
                Progress::Terminal
            ) {
                break;
            }
        }
        let status = runtime.store.run_header(&run).await.unwrap().status;
        assert!(status.is_terminal());
        let expected = if backpressure {
            ExecutionBoundary::InputWait(run)
        } else {
            ExecutionBoundary::Terminal(run)
        };
        assert_eq!(rx.try_recv().unwrap(), expected);
        assert!(rx.try_recv().is_err());
    }
}

async fn wait_for_review(
    runtime: Arc<Runtime>,
    context: HostContext,
    lease: RunLease,
) -> (Arc<Runtime>, HostContext, RunLease, WaitId) {
    for _ in 0..32 {
        match tick(runtime.clone(), lease.clone(), 1).await.unwrap() {
            Progress::Changed => {},
            Progress::Blocked | Progress::Quiescent { .. } => {
                let waits = super::super::control::all(&runtime, &lease, RecordFamily::Wait)
                    .await
                    .unwrap();
                assert_eq!(waits.len(), 1);
                assert_eq!(string(&waits[0].payload, "state").unwrap(), "open");
                return (runtime, context, lease, waits[0].key.id.parse().unwrap());
            },
            Progress::Terminal => panic!("run terminated before opening its wait"),
        }
    }
    panic!("run did not become blocked")
}

pub(in crate::execution) async fn accept_reply(
    runtime: &Runtime,
    context: &HostContext,
    lease: &RunLease,
    wait: WaitId,
) {
    let value = Value::Bool(false);
    let command = host::Command {
        run: lease.run_id().clone(),
        context: context.clone(),
        method: "submit_reply".into(),
        target: wait.to_string(),
        key: "reply".into(),
        digest: host_request_digest(
            context.principal(),
            "submit_reply",
            &wait.to_string(),
            &value,
            &runtime.config.limits,
        )
        .unwrap(),
        operation: host::Operation::Reply {
            wait,
            value: value.clone(),
        },
    };
    // The same authorization, typing, receipt and fenced commit used by the host
    // actor, without a scheduler introducing any uncontrolled execution ticks.
    let (response, writes) = host::reply_writes(runtime, lease, &command, wait, &value)
        .await
        .unwrap();
    assert_eq!(string(&response, "disposition").unwrap(), "accepted");
    commit(
        runtime,
        lease,
        format!("reply:{wait}:{}", command.digest),
        writes,
        None,
    )
    .await
    .unwrap();
}

pub(in crate::execution) async fn root_state(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
) -> ScopeState {
    scope_state(runtime, lease, None).await
}

async fn scope_state(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: Option<ScopeInstanceId>,
) -> ScopeState {
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let id = scope.unwrap_or(header.root_scope);
    let scope_id = id.to_string();
    let record = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Scope, id))
        .await
        .unwrap();
    let executable = runtime.admitted(header.fingerprint).await.unwrap();
    let definition = executable.document().fields().scopes
        [&digest(&record.payload, "definition_digest").unwrap()]
        .clone();
    let nodes = super::super::control::all(runtime, lease, RecordFamily::Invocation)
        .await
        .unwrap()
        .into_iter()
        .filter(|node| string(&node.payload, "scope_instance_id").unwrap() == scope_id)
        .map(|record| {
            (
                string(&record.payload, "local_id")
                    .unwrap()
                    .parse()
                    .unwrap(),
                record,
            )
        })
        .collect();
    ScopeState {
        site: use_site(&record.payload).unwrap(),
        context: HostContext::new(
            string(&record.payload, "principal").unwrap(),
            &runtime.config.limits,
        )
        .unwrap(),
        record,
        executable,
        definition: definition.into(),
        id,
        nodes,
    }
}

#[actix::test]
async fn guard_read_failure_is_not_reinterpreted_as_an_unpersisted_guard() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    runtime.store.clone().close().await.unwrap();
    let error = guard(
        &runtime,
        &lease,
        &scope,
        ExpressionSite::NodeGuard("review".parse().unwrap()),
        format!("{}:node:review", scope.id),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, RuntimeError::Storage(StoreError::Closed)));
}

#[actix::test]
async fn unselected_source_checkpoints_are_not_interpreted() {
    let (runtime, _, lease, _) = waiting_run().await;
    let mut scope = root_state(&runtime, &lease).await;
    let edge = scope.definition.fields().edges.iter()
        .find(|edge| matches!(edge.destination(), EdgeDestination::Input { node, .. } if node.as_str() == "consume"))
        .unwrap();
    // The candidate source is deliberately unreadable. A false persisted guard
    // must make that checkpoint irrelevant to binding reduction.
    scope.nodes.get_mut("review").unwrap().payload = Value::Null;
    let false_guard = object([
        ("value", Value::Bool(false)),
        ("failure", Value::Null),
        ("causes", Value::Array(vec![])),
        (
            "influence_labels",
            SecurityLabels::default()
                .to_value(&runtime.config.limits)
                .unwrap(),
        ),
    ])
    .unwrap();
    // Use a fresh guard key by cloning the edge under a new identity.
    let mut fields = scope.definition.fields().clone();
    let index = fields
        .edges
        .iter()
        .position(|candidate| candidate.id() == edge.id())
        .unwrap();
    fields.edges[index] = Edge::new(
        "false_source".parse().unwrap(),
        edge.source().clone(),
        edge.destination().clone(),
    );
    let destination = fields.edges[index].destination().clone();
    scope.definition = Scope::new(fields, &runtime.config.limits).unwrap().into();
    commit(
        &runtime,
        &lease,
        "false-source-guard".into(),
        vec![insert(
            RecordFamily::Guard,
            format!("{}:edge:false_source", scope.id),
            false_guard,
            true,
        )],
        None,
    )
    .await
    .unwrap();
    let (selected, _) = bindings(
        &runtime,
        &lease,
        &scope,
        vec![("answer".parse().unwrap(), destination)],
    )
    .await
    .unwrap();
    assert!(matches!(selected["answer"], BindingDecision::Absent { .. }));
}

async fn assert_replay(runtime: &Runtime, lease: &RunLease) {
    let mut sequence = 0;
    let mut replay = None;
    loop {
        let page = runtime
            .store
            .journal(lease.run_id(), sequence, 1)
            .await
            .unwrap();
        let Some(entry) = page.first() else {
            break;
        };
        sequence = entry.sequence;
        if let Some(replay) = &mut replay {
            ReplayState::apply(replay, entry, &runtime.config.limits).unwrap();
        } else {
            replay = Some(ReplayState::begin(entry, &runtime.config.limits).unwrap());
        }
    }
    let replay = replay.unwrap();
    assert_eq!(
        replay.header(),
        &runtime.store.run_header(lease.run_id()).await.unwrap()
    );
    for family in [
        RecordFamily::Scope,
        RecordFamily::Invocation,
        RecordFamily::Wait,
        RecordFamily::Reply,
    ] {
        for record in super::super::control::all(runtime, lease, family)
            .await
            .unwrap()
        {
            assert_eq!(replay.record(&record.key), Some(&record));
        }
    }
}

#[test]
fn host_reply_during_external_work_scans_invalidates_the_entire_progress_observation() {
    actix::System::new().block_on(async {
        for stage in [
            Stage::BeforeWaitScan,
            Stage::BeforeInvocationScan,
            Stage::AfterExternalScans,
        ] {
            let (runtime, context, lease, wait) = waiting_run().await;
            let before = runtime.store.run_header(lease.run_id()).await.unwrap();
            runtime.quiescent.lock().unwrap().clear();
            let probe = Probe {
                stage,
                reached: Notify::new(),
                release: Notify::new(),
            };
            // Timeout is only a watchdog; Notify establishes the interleaving.
            let (progress, ()) = tokio::time::timeout(Duration::from_secs(30), async {
                tokio::join!(
                    tick_observed(runtime.clone(), lease.clone(), 1, Some(&probe)),
                    async {
                        probe.reached.notified().await;
                        assert_eq!(
                            runtime
                                .store
                                .run_header(lease.run_id())
                                .await
                                .unwrap()
                                .sequence,
                            before.sequence
                        );
                        accept_reply(&runtime, &context, &lease, wait).await;
                        assert_eq!(
                            runtime
                                .store
                                .run_header(lease.run_id())
                                .await
                                .unwrap()
                                .sequence,
                            before.sequence + 1
                        );
                        probe.release.notify_one();
                    }
                )
            })
            .await
            .expect("execution did not reach and resume its observation checkpoint");
            assert!(
                matches!(progress, Ok(Progress::Changed)),
                "{stage:?}: {progress:?}"
            );
            assert!(runtime.quiescent.lock().unwrap().is_empty());
            assert_completed_reply(runtime, context, lease, wait).await;
        }
    });
}

pub(in crate::execution) async fn assert_completed_reply(
    runtime: Arc<Runtime>,
    context: HostContext,
    lease: RunLease,
    wait: WaitId,
) {
    for _ in 0..32 {
        if matches!(
            recovery::drive(runtime.clone(), lease.clone(), false, 1)
                .await
                .unwrap(),
            Progress::Terminal
        ) {
            break;
        }
    }
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert_eq!(header.status, RunStatus::Succeeded);
    let root = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Scope, header.root_scope))
        .await
        .unwrap();
    let output = entry(field(field(&root.payload, "outputs").unwrap(), "result").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        runtime.read_artifact(&context, output).await.unwrap().value,
        Value::Bool(false)
    );
    let accepted = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Wait, wait))
        .await
        .unwrap();
    assert!(accepted.final_record);
    assert_eq!(string(&accepted.payload, "state").unwrap(), "accepted");
    let terminal = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert_eq!(
        runtime
            .submit_reply(&context, wait, Value::Bool(false), "reply")
            .await
            .unwrap()
            .disposition,
        "accepted"
    );
    assert_eq!(
        runtime
            .submit_reply(&context, wait, Value::Bool(true), "reply")
            .await
            .unwrap_err()
            .code(),
        FailureCode::IdempotencyConflict
    );
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        terminal
    );
    assert_replay(&runtime, &lease).await;
}

async fn cancel_wait_only(runtime: &Arc<Runtime>, lease: &RunLease, wait: WaitId) {
    // Fault injection: an active wait invocation with a terminal cancelled wait
    // has neither runnable work nor an external event that can unblock it.
    let record = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Wait, wait))
        .await
        .unwrap();
    commit(
        runtime,
        lease,
        "break-wait".into(),
        vec![update(
            &record,
            replace(
                &record.payload,
                [("state", Value::Text("cancelled".into()))],
            )
            .unwrap(),
            true,
        )],
        None,
    )
    .await
    .unwrap();
}

#[test]
fn stable_open_wait_blocks_but_stable_impossible_wait_state_still_fails_invariant() {
    actix::System::new().block_on(async {
        let (runtime, _, lease, wait) = waiting_run().await;
        let before = runtime.store.run_header(lease.run_id()).await.unwrap();
        assert!(matches!(
            tick(runtime.clone(), lease.clone(), 1).await.unwrap(),
            Progress::Quiescent { .. }
        ));
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            before
        );
        cancel_wait_only(&runtime, &lease, wait).await;
        let stable = runtime.store.run_header(lease.run_id()).await.unwrap();
        assert_eq!(
            tick(runtime.clone(), lease.clone(), 1)
                .await
                .err()
                .unwrap()
                .code(),
            FailureCode::Invariant
        );
        assert_eq!(
            runtime.store.run_header(lease.run_id()).await.unwrap(),
            stable
        );
        assert!(matches!(
            recovery::drive(runtime.clone(), lease.clone(), false, 1)
                .await
                .unwrap(),
            Progress::Terminal
        ));
        let header = runtime.store.run_header(lease.run_id()).await.unwrap();
        assert_eq!(header.status, RunStatus::Failed);
        let root = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Scope, header.root_scope))
            .await
            .unwrap();
        assert_eq!(
            failure(&root.payload, &runtime.config.limits)
                .unwrap()
                .code(),
            FailureCode::Invariant
        );
        assert_replay(&runtime, &lease).await;
    });
}

#[test]
fn due_node_and_run_deadlines_are_progress_not_quiescence_or_invariant_failures() {
    actix::System::new().block_on(async {
        for now in [1500, 2000] {
            let (runtime, _, lease, wait) = waiting_run().await;
            let runtime = Arc::new(
                Arc::try_unwrap(runtime)
                    .ok()
                    .unwrap()
                    .with_clock(Arc::new(Clock(now))),
            );
            if now == 1500 {
                // The node deadline is due before its enclosing scope deadline.
                assert!(matches!(
                    tick(runtime.clone(), lease.clone(), 1).await.unwrap(),
                    Progress::Changed
                ));
                let invocation =
                    super::super::control::all(&runtime, &lease, RecordFamily::Invocation)
                        .await
                        .unwrap()
                        .into_iter()
                        .find(|r| string(&r.payload, "local_id").unwrap() == "review")
                        .unwrap();
                assert!(invocation.final_record);
                assert_eq!(string(&invocation.payload, "status").unwrap(), "failed");
                assert_eq!(
                    failure(&invocation.payload, &runtime.config.limits)
                        .unwrap()
                        .code(),
                    FailureCode::Timeout
                );
                assert_eq!(
                    runtime
                        .store
                        .run_header(lease.run_id())
                        .await
                        .unwrap()
                        .status,
                    RunStatus::Running
                );
            } else {
                assert_run_timeout(&runtime, &lease).await;
            }
            let wait = runtime
                .store
                .record(lease.run_id(), &key(RecordFamily::Wait, wait))
                .await
                .unwrap();
            assert!(wait.final_record);
            assert_eq!(string(&wait.payload, "state").unwrap(), "cancelled");
            assert_replay(&runtime, &lease).await;
        }
    });
}

async fn assert_run_timeout(runtime: &Arc<Runtime>, lease: &RunLease) {
    // Whole-run deadline enforcement must remain responsive even when
    // the last execution observation reported an open external wait.
    super::super::control::enforce(runtime.clone(), lease.clone())
        .await
        .unwrap();
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert_eq!(header.status, RunStatus::Failed);
    let root = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Scope, header.root_scope))
        .await
        .unwrap();
    assert_eq!(
        failure(&root.payload, &runtime.config.limits)
            .unwrap()
            .code(),
        FailureCode::Timeout
    );
}
