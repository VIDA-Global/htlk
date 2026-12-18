use super::*;
#[cfg(feature = "sqlite")]
mod callbacks;
mod events;
#[cfg(feature = "sqlite")]
mod late;
mod queue;
mod registrations;
mod streams;

pub(super) fn pending(token: i64) -> (PendingRequest, oneshot::Receiver<McpClientReply>) {
    let (reply, receiver) = oneshot::channel();
    (
        PendingRequest {
            parent: None,
            task_creation: true,
            task_target: None,
            progress: Some((McpProgressToken::integer(token), Default::default())),
            subscription: None,
            task_key: None,
            reply,
            limits: Limits::default(),
            sent: Arc::new(AtomicBool::new(true)),
            cancellation: Arc::new(McpCancellation::new()),
            deadline: tokio::time::Instant::now() + Duration::from_secs(30),
            context: None,
        },
        receiver,
    )
}

pub(super) struct Fixture {
    pub(super) wire: Arc<Wire>,
    registry: Registry,
    stop: Arc<McpCancellation>,
    lifetime: Arc<McpCancellation>,
}

pub(super) async fn open() -> Fixture {
    with_request_limit(2).await
}

pub(super) async fn with_request_limit(requests_per_session: usize) -> Fixture {
    let bounds = McpClientLimits {
        pending_requests: 2,
        requests_per_session,
        callbacks: 2,
        ..Default::default()
    };
    configured(McpClientConfig::new(bounds, BTreeMap::new(), None).unwrap()).await
}

pub(super) async fn configured(config: McpClientConfig) -> Fixture {
    advertised(config, "{}").await
}

pub(super) async fn advertised(mut config: McpClientConfig, capabilities: &str) -> Fixture {
    let limits = Limits::default();
    // The local peer answers initialize immediately. A dropped response must
    // fail fixture setup within the test budget, even with several peers.
    config.limits.timeout_ms = config.limits.timeout_ms.min(2_000);
    let config = Arc::new(config);
    let stop = Arc::new(McpCancellation::new());
    let lifetime = Arc::new(McpCancellation::new());
    let registry = Registry::default();
    let executors = workers::Executors::launch(&config, stop.clone()).unwrap();
    let (dispatcher, _commands) = mpsc::channel(1);
    let host = HostContext::new("host".into(), &limits).unwrap();
    let owner = match &config.persistence {
        Some(p) => p
            .acquire_owner(&host, "shutdown-test", 120_000)
            .await
            .unwrap(),
        None => McpOwner::new(
            host,
            McpOwnerScope::Host("shutdown-test".into()),
            1,
            &limits,
        )
        .unwrap(),
    };
    let server = ServerIdentity::new(
        "test".into(),
        McpTransport::Stdio,
        "fixture".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    let wire = Supervisor{registry:registry.clone(), config, executors, stop:stop.clone(), epochs:Arc::new(AtomicU64::new(1)),dispatcher}.open(Opening{owner, server, endpoint:McpEndpoint::Stdio {
        program: "node".into(),
        arguments: vec!["-e".into(), r#"require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const {id, method} = JSON.parse(line);
            if (method === 'initialize') console.log(JSON.stringify({jsonrpc:'2.0', id, result:{protocolVersion:'2025-11-25',capabilities:JSON.parse(process.argv[1]),serverInfo:{name:'fixture',version:'1'}}}));
        });"#.into(), capabilities.into()],
        environment: BTreeMap::new(),
    }, limits, lifetime:lifetime.clone()}).await.unwrap();

    Fixture {
        wire,
        registry,
        stop,
        lifetime,
    }
}

#[actix::test]
async fn closing_an_idle_wire_releases_registry_capacity_without_another_open() {
    let fixture = open().await;
    assert_eq!(fixture.registry.lock().unwrap().wires.len(), 1);
    fixture.wire.close().await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !fixture.registry.lock().unwrap().wires.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("closed wire retained by the supervisor");
}

#[actix::test]
async fn owner_shutdown_waits_for_an_evicted_wire() {
    let Fixture {
        wire,
        registry,
        stop,
        lifetime,
    } = open().await;
    // Force the lookup watcher to win the race while the wire is still open.
    let hold = wire.cleanup.lock().await;
    lifetime.cancel();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !registry.lock().unwrap().sessions.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("lookup watcher did not retire the session");
    stop.cancel();
    let mut jobs = tokio::task::JoinSet::new();
    let mut drain = std::pin::pin!(drain_shutdown(
        McpTiming::default().drain,
        &registry,
        &mut jobs
    ));
    std::future::poll_fn(|context| {
        use std::future::Future as _;
        assert!(
            drain.as_mut().poll(context).is_pending(),
            "owner acknowledged shutdown before wire cleanup"
        );
        std::task::Poll::Ready(())
    })
    .await;
    drop(hold);
    drain.await.unwrap();
    assert!(*wire.closed.borrow());
}
