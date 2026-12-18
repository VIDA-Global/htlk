use super::super::super::tests::pending;
use super::*;
use crate::{
    clock::CoordinatorClock,
    identity::{AttemptId, InvocationId, RunId, ScopeInstanceId},
    records::SecurityLabels,
    store::SqliteStore,
};
use std::sync::atomic::AtomicI64;

struct Clock(AtomicI64);

impl CoordinatorClock for Clock {
    fn now_ms(&self) -> Result<i64, RuntimeFailure> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

async fn persistence(clock: Arc<Clock>) -> McpClientPersistence {
    McpClientPersistence::new(
        SqliteStore::in_memory(Default::default()).await.unwrap(),
        clock,
    )
}

#[actix::test]
async fn related_host_task_keeps_recorded_protection_and_deadline_despite_clock_advance() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let clock = Arc::new(Clock(AtomicI64::new(1000)));
    let db = persistence(clock.clone()).await;
    let (unrelated, _) = pending(17);
    let cancellation = unrelated.cancellation.clone();
    let id = McpRequestId::Integer(17);
    wire.pending.lock().unwrap().insert(id.clone(), unrelated);
    let task=JsonDocument::new(br#"{"taskId":"prior","status":"working","createdAt":"2026-01-01T00:00:00Z","lastUpdatedAt":"2026-01-01T00:00:00Z","ttl":null}"#,&wire.limits).unwrap();
    let record = McpRemoteTaskRecord {
        key: Digest::from_bytes([3; 32]),
        task: Some(McpTaskState::from_document(task, &wire.limits).unwrap()),
        origin: None,
        labels: SecurityLabels::new(vec!["protected".into()], &wire.limits).unwrap(),
        deadline_ms: 11000,
        expires_ms: None,
        acceptance: None,
        final_payload: None,
        result_status: None,
        create_error: None,
    };
    let scope = wire.scope(Some(id), Some(&record), &db).unwrap();
    cancellation.cancel();
    clock.0.store(9000, Ordering::SeqCst);
    let ctx = wire
        .context(
            scope,
            record.key,
            McpRequestId::Integer(2),
            Some(&record),
            &db,
        )
        .unwrap();
    assert_eq!(ctx.attribution, McpAttribution::RelatedTask);
    assert_eq!(ctx.task_id.as_deref(), Some("prior"));
    assert!(ctx.originating_request_id.is_none() && !ctx.cancellation.is_cancelled());
    assert!(ctx.deadline_ms <= record.deadline_ms, "{}", ctx.deadline_ms);
    assert_eq!(ctx.labels, record.labels);
    wire.close().await;
}

#[actix::test]
async fn stdio_without_a_unique_request_cannot_borrow_its_cancellation_or_graph_authority() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let db = persistence(Arc::new(Clock(AtomicI64::new(1)))).await;
    let make = |id| {
        wire.context(
            wire.scope(id, None, &db)?,
            Digest::from_bytes([8; 32]),
            McpRequestId::Integer(9),
            None,
            &db,
        )
    };
    assert_eq!(make(None).unwrap().attribution, McpAttribution::Session);
    let id = McpRequestId::Integer(4);
    let (request, _) = pending(4);
    let stop = request.cancellation.clone();
    wire.pending.lock().unwrap().insert(id.clone(), request);
    let sole = make(None).unwrap();
    assert_eq!(sole.attribution, McpAttribution::SerializedOperation);
    assert_eq!(sole.originating_request_id, Some(id.clone()));
    wire.pending
        .lock()
        .unwrap()
        .insert(McpRequestId::Integer(5), pending(5).0);
    let many = make(None).unwrap();
    stop.cancel();
    assert!(sole.cancellation.is_cancelled());
    assert_eq!(many.attribution, McpAttribution::Session);
    assert!(!many.cancellation.is_cancelled());
    let run_id = RunId::new("other".into(), &wire.limits).unwrap();
    let scope = ScopeInstanceId::root(&run_id, &wire.limits).unwrap();
    let invocation_id = InvocationId::new(scope, &"work".parse().unwrap(), &wire.limits).unwrap();
    let attempt_id = AttemptId::new(invocation_id, 1, &wire.limits).unwrap();
    for server in [
        wire.server.digest(&wire.limits).unwrap(),
        Digest::from_bytes([1; 32]),
    ] {
        let operation = McpAttemptContext {
            origin: McpOperationOrigin {
                run_id: run_id.clone(),
                invocation_id,
                attempt_id,
            },
            server,
            deadline_ms: 100,
            labels: Default::default(),
            graph_attempt: None,
        };
        wire.pending.lock().unwrap().get_mut(&id).unwrap().context = Some(operation);
        assert_eq!(
            make(Some(id.clone())).err().unwrap().code(),
            FailureCode::McpIdentity
        );
    }
    wire.close().await;
}
