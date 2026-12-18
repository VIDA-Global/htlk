use super::*;

struct Sink(mpsc::UnboundedSender<McpClientEvent>);

impl McpEventHandler for Sink {
    fn receive<'a>(&'a self, event: McpClientEvent) -> McpFuture<'a, ()> {
        Box::pin(async move {
            let reject = event.method == "reject";
            self.0.send(event).unwrap();
            if reject {
                return Err(fail(FailureCode::Policy));
            }
            Ok(())
        })
    }
}

fn sink() -> (McpClientConfig, mpsc::UnboundedReceiver<McpClientEvent>) {
    let (send, receive) = mpsc::unbounded_channel();
    let limits = McpClientLimits {
        events: 2,
        ..Default::default()
    };
    (
        McpClientConfig::new(limits, BTreeMap::new(), Some(Arc::new(Sink(send)))).unwrap(),
        receive,
    )
}

async fn ended(wire: &Arc<Wire>, reason: McpSessionEnd) {
    tokio::time::timeout(Duration::from_secs(5), wire.stop.cancelled())
        .await
        .unwrap();
    wire.close().await;
    assert_eq!(wire.session().ended(), Some(reason));
}

#[actix::test]
async fn unavailable_progress_capacity_reports_the_request_without_exposing_remote_task_data() {
    let (config, mut events) = sink();
    let fixture = configured(config).await;
    let wire = &fixture.wire;
    let id = McpRequestId::Integer(42);
    let (mut request, _receiver) = pending(42);
    let lease = wire.take_task_progress(&id, &mut request);
    let json = r#"{"taskId":"private","status":"working","createdAt":"2025-01-01T00:00:00Z","lastUpdatedAt":"2025-01-01T00:00:00Z","ttl":null}"#;
    let state = McpTaskState::from_document(
        JsonDocument::new(json.as_bytes(), &wire.limits).unwrap(),
        &wire.limits,
    )
    .unwrap();
    let capacity = wire.memory.available_permits();
    let hold = wire.reserve(capacity - 256).unwrap();
    wire.install_task_progress(&id, lease, &state);
    drop(hold);
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.method, "htlk/progress_unavailable");
    assert_eq!(
        event.params.value(),
        &obj([
            ("request_id", Value::Integer(42)),
            (
                "code",
                Value::Text(FailureCode::McpTransport.as_str().into())
            )
        ])
        .unwrap()
    );
    assert!(wire.task_progress.lock().unwrap().is_empty());
    assert_eq!(wire.session().ended(), None);
    wire.close().await;
}

#[actix::test]
async fn rejected_delivery_stops_ordered_events_and_releases_the_queue_budget() {
    let (config, mut events) = sink();
    let fixture = configured(config).await;
    let wire = &fixture.wire;
    let capacity = wire.memory.available_permits();
    for method in ["accept", "reject"] {
        wire.local_event(method, obj([]).unwrap()).unwrap();
    }
    ended(wire, McpSessionEnd::EventHandler).await;
    let first = events.try_recv().unwrap();
    let second = events.try_recv().unwrap();
    assert_eq!(
        (first.method.as_str(), second.method.as_str()),
        ("accept", "reject")
    );
    assert_ne!(first.event_id, second.event_id);
    assert_eq!(first.epoch, wire.epoch);
    assert_eq!(first.owner.key(), wire.owner.key());
    assert_eq!(wire.memory.available_permits(), capacity);
}

#[actix::test]
async fn a_full_queue_cancels_the_wire_before_any_event_can_be_delivered() {
    let (config, mut events) = sink();
    let fixture = configured(config).await;
    let wire = &fixture.wire;
    let capacity = wire.memory.available_permits();
    // Fill the queue without yielding the reader's single-threaded runtime.
    for _ in 0..2 {
        wire.local_event("queued", obj([]).unwrap()).unwrap();
    }
    assert_eq!(
        wire.local_event("overflow", obj([]).unwrap())
            .unwrap_err()
            .code(),
        FailureCode::Budget
    );
    ended(wire, McpSessionEnd::EventOverflow).await;
    assert!(events.try_recv().is_err());
    assert_eq!(wire.memory.available_permits(), capacity);
}

#[cfg(feature = "sqlite")]
#[actix::test]
async fn released_owner_cannot_deliver_a_queued_event() {
    let (config, mut events) = sink();
    let store = crate::store::SqliteStore::in_memory(Default::default())
        .await
        .unwrap();
    let persistence = McpClientPersistence::new(store, Arc::new(crate::clock::SystemClock));
    let fixture = configured(config.with_persistence(persistence.clone())).await;
    let wire = &fixture.wire;
    persistence.release_owner(&wire.owner).await.unwrap();
    wire.local_event("stale", obj([]).unwrap()).unwrap();
    ended(wire, McpSessionEnd::Cancelled).await;
    assert!(events.try_recv().is_err());
}
