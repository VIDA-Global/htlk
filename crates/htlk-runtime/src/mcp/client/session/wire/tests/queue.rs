use super::*;

fn request(wire: &Arc<Wire>, age: Duration) -> (Command, oneshot::Receiver<Handoff>) {
    let request = wire.default_request("ping", obj([]).unwrap(), Arc::new(McpCancellation::new()));
    let reservation = wire.reserve_request(&request).unwrap();
    let (reply, receive) = oneshot::channel();
    (
        Command::Request {
            queued_at: std::time::Instant::now() - age,
            wire: wire.clone(),
            request,
            reply,
            reservation,
            context: None,
            task_key: None,
            parent: None,
        },
        receive,
    )
}

fn supervisor(f: &Fixture, dispatcher: mpsc::Sender<Command>) -> Supervisor {
    Supervisor {
        registry: f.registry.clone(),
        config: f.wire.config.clone(),
        executors: f.wire.executors.clone(),
        stop: f.stop.clone(),
        epochs: Arc::new(AtomicU64::new(2)),
        dispatcher,
    }
}

async fn rejected(receive: oneshot::Receiver<Handoff>, code: FailureCode) {
    let reply = receive.await.unwrap().take();
    assert_eq!(reply.delivery, McpDelivery::NotSent);
    assert!(reply.request_id.is_none());
    assert_eq!(reply.result.unwrap_err().code(), code);
}

#[actix::test]
async fn expiry_in_the_dispatch_queue_consumes_neither_wire_identity_nor_reply_capacity() {
    let f = open().await;
    let (send, receive) = mpsc::channel(1);
    let supervisor = supervisor(&f, send.clone());
    let permits = f.wire.memory.available_permits();
    let next = f.wire.next.load(Ordering::Relaxed);
    let (command, reply) = request(
        &f.wire,
        Duration::from_millis(f.wire.config.limits.timeout_ms),
    );
    send.try_send(command).unwrap();
    let check = async {
        rejected(reply, FailureCode::McpTimeout).await;
        assert_eq!(f.wire.next.load(Ordering::Relaxed), next);
        assert!(f.wire.pending.lock().unwrap().is_empty());
        assert_eq!(f.wire.memory.available_permits(), permits);
        f.stop.cancel();
    };
    let (result, ()) = tokio::join!(supervisor.serve(receive), check);
    result.unwrap();
}

#[actix::test]
async fn an_outstanding_ping_bounds_both_queued_requests_and_session_openings() {
    let limits = McpClientLimits {
        pending_requests: 1,
        ..Default::default()
    };
    let f = configured(McpClientConfig::new(limits, Default::default(), None).unwrap()).await;
    let wire = &f.wire;
    let (send, receive) = mpsc::channel(2);
    let supervisor = supervisor(&f, send.clone());
    let (first, held) = request(wire, Duration::ZERO);
    send.try_send(first).unwrap();
    let check = async {
        // The fixture handles initialization but deliberately never answers ping.
        tokio::time::timeout(Duration::from_secs(5), async {
            while !wire
                .pending
                .lock()
                .unwrap()
                .values()
                .any(|p| p.sent.load(Ordering::Acquire))
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let next = wire.next.load(Ordering::Relaxed);
        let (other, rejected_request) = request(wire, Duration::ZERO);
        send.try_send(other).unwrap();
        let (reply, opened) = oneshot::channel();
        send.try_send(Command::Open {
            owner: wire.owner.clone(),
            server: wire.server.clone(),
            limits: wire.limits.clone(),
            endpoint: McpEndpoint::Stdio {
                program: "node".into(),
                arguments: vec![],
                environment: Default::default(),
            },
            lifetime: f.lifetime.clone(),
            reply,
        })
        .unwrap();
        rejected(rejected_request, FailureCode::McpTransport).await;
        assert_eq!(
            opened.await.unwrap().err().unwrap().code(),
            FailureCode::McpTransport
        );
        assert_eq!(wire.next.load(Ordering::Relaxed), next);
        assert_eq!(wire.pending.lock().unwrap().len(), 1);
        f.stop.cancel();
        drop(held);
    };
    let (result, ()) = tokio::join!(supervisor.serve(receive), check);
    result.unwrap();
}
