use super::*;
use crate::inspection::{
    ContentKind, DiscoveryTarget, InspectionContext, InspectionPolicy, InspectionTarget,
};
use htlk_executable::InspectionQuery;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Grants {
    calls: AtomicUsize,
    labels: SecurityLabels,
}

impl InspectionPolicy for Grants {
    fn workflow_labels(
        &self,
        context: &InspectionContext,
        q: InspectionQuery,
    ) -> Option<SecurityLabels> {
        assert_eq!(context.host().principal(), "alice");
        assert_eq!(q, InspectionQuery::OpenCaller);
        self.calls.fetch_add(1, Ordering::SeqCst);
        Some(self.labels.clone())
    }

    fn discover(&self, c: &InspectionContext, target: &DiscoveryTarget<'_>) -> bool {
        c.caller_run() == Some(target.reference.run_id())
    }

    fn structure(&self, _: &InspectionContext, _: &InspectionTarget<'_>) -> bool {
        false
    }

    fn content(&self, _: &InspectionContext, _: &InspectionTarget<'_>, _: ContentKind) -> bool {
        false
    }
}

fn scope() -> Scope {
    let l = Limits::default();
    let q = InspectionQuery::OpenCaller;
    let mut node = NodeFields::new("pin".parse().unwrap(), Operation::Inspect(q));
    (node.inputs, node.outputs) = q.ports(&l).unwrap();
    Scope::new(
        ScopeFields {
            inputs: ports("request", BuiltinType::Json),
            outputs: node.outputs.clone(),
            nodes: vec![Node::new(node, &l).unwrap()],
            edges: vec![Edge::new(
                "result".parse().unwrap(),
                EdgeSource::Output {
                    node: "pin".parse().unwrap(),
                    port: "value".parse().unwrap(),
                },
                EdgeDestination::Output("value".parse().unwrap()),
            )],
            ..Default::default()
        },
        &l,
    )
    .unwrap()
}

async fn ready(labels: SecurityLabels) -> (Arc<Runtime>, RunLease, Arc<Grants>, ScopeState) {
    let (runtime, _, lease) = start_scope(scope(), 65536).await;
    let grants = Arc::new(Grants {
        calls: AtomicUsize::new(0),
        labels,
    });
    let runtime = Arc::new(
        Arc::into_inner(runtime)
            .unwrap()
            .with_inspection_policy(grants.clone()),
    );
    for _ in 0..10 {
        let state = root_state(&runtime, &lease).await;
        if let Some(record) = state.nodes.values().next()
            && !InvocationCheckpoint::parse(record, &runtime.config.limits)
                .unwrap()
                .is_pending()
        {
            return (runtime, lease, grants, state);
        }
        tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    }
    panic!("inspection not admitted")
}

#[actix::test]
async fn stale_snapshot_proposal_cannot_commit_and_replay_never_reissues_the_query() {
    let labels = SecurityLabels::new(vec!["confidential".into()], &Limits::default()).unwrap();
    let (runtime, lease, grants, state) = ready(labels).await;
    let node = &state.definition.fields().nodes[0];
    let record = &state.nodes[node.id()];
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert_eq!(grants.calls.load(Ordering::SeqCst), 0);
    operate(&runtime, &lease, &state, node, record, None)
        .await
        .unwrap();
    let committed = runtime.store.run_header(lease.run_id()).await.unwrap();
    assert!(committed.sequence > before.sequence);
    assert_eq!(grants.calls.load(Ordering::SeqCst), 1);
    assert_replay(&runtime, &lease).await;
    assert_eq!(grants.calls.load(Ordering::SeqCst), 1);
    let stale = operate(&runtime, &lease, &state, node, record, None).await;
    assert!(stale.is_err());
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        committed
    );
    let saved = root_state(&runtime, &lease).await;
    let influence = labels_of(&saved.nodes[node.id()]);
    assert_eq!(influence.as_slice(), ["confidential"]);
}

fn labels_of(record: &StoredRecord) -> SecurityLabels {
    labels(&record.payload, &Limits::default()).unwrap()
}

#[actix::test]
async fn expired_processing_cannot_dispatch_and_a_replaced_owner_cannot_publish() {
    let labels = SecurityLabels::new(vec!["private".into()], &Limits::default()).unwrap();
    let (runtime, lease, grants, state) = ready(labels).await;
    let node = &state.definition.fields().nodes[0];
    let record = &state.nodes[node.id()];
    let attempt = || operate(&runtime, &lease, &state, node, record, None);
    let before = runtime.store.inspection_position().await.unwrap();
    let expired = processing::DEADLINE
        .scope(std::time::Instant::now(), attempt())
        .await;
    assert_eq!(expired.unwrap_err().code(), FailureCode::Budget);
    assert_eq!(grants.calls.load(Ordering::SeqCst), 0);
    assert_eq!(runtime.store.inspection_position().await.unwrap(), before);
    let replacement = runtime
        .store
        .acquire(lease.run_id(), "new-owner".into(), 10001, 20000)
        .await
        .unwrap();
    assert!(replacement.fence() > lease.fence());
    let handoff = runtime.store.inspection_position().await.unwrap();
    assert!(attempt().await.is_err());
    assert_eq!(grants.calls.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.store.inspection_position().await.unwrap(), handoff);
    assert_eq!(
        &root_state(&runtime, &replacement).await.nodes[node.id()],
        record
    );
    assert_replay(&runtime, &replacement).await;
}

#[actix::test]
async fn cancelling_before_acceptance_fences_the_in_flight_observation() {
    use crate::execution::control::{Target, stop};
    let labels = SecurityLabels::new(vec!["private".into()], &Limits::default()).unwrap();
    let (runtime, lease, _, state) = ready(labels).await;
    let node = &state.definition.fields().nodes[0];
    let record = &state.nodes[node.id()];
    stop(
        &runtime,
        &lease,
        Target::Run,
        FailureCode::Cancelled,
        true,
        vec![],
    )
    .await
    .unwrap();
    let cancelled = runtime.store.inspection_position().await.unwrap();
    assert!(
        operate(&runtime, &lease, &state, node, record, None)
            .await
            .is_err()
    );
    assert_eq!(
        runtime.store.inspection_position().await.unwrap(),
        cancelled
    );
    assert_replay(&runtime, &lease).await;
}

#[actix::test]
async fn empty_host_classification_cannot_publish_even_an_own_run_pin() {
    let (runtime, lease, grants, state) = ready(SecurityLabels::default()).await;
    let node = &state.definition.fields().nodes[0];
    operate(
        &runtime,
        &lease,
        &state,
        node,
        &state.nodes[node.id()],
        None,
    )
    .await
    .unwrap();
    let saved = root_state(&runtime, &lease).await;
    let payload = &saved.nodes[node.id()].payload;
    assert_eq!(
        string(field(payload, "failure").unwrap(), "code").unwrap(),
        "E_POLICY"
    );
    assert_eq!(grants.calls.load(Ordering::SeqCst), 1);
}
