use super::*;
use crate::{clock::SystemClock, store::SqliteStore};
use htlk_executable::McpTransport;

fn opening(owner: &McpOwner) -> Opening {
    let limits = Limits::default();
    let server = ServerIdentity::new(
        "lifecycle".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    Opening {
        owner: owner.clone(),
        server,
        limits,
        lifetime: Arc::new(McpCancellation::new()),
        endpoint: McpEndpoint::Stdio {
            program: "node".into(),
            arguments: vec!["-e".into(), "process.stdin.resume()".into()],
            environment: Default::default(),
        },
    }
}

async fn fixture() -> (Supervisor, McpOwner, SqliteStore) {
    let db = SqliteStore::in_memory(Default::default()).await.unwrap();
    let actor = HostContext::new("operator".into(), &Limits::default()).unwrap();
    let persistence = McpClientPersistence::new(db.clone(), Arc::new(SystemClock));
    let owner = persistence
        .acquire_owner(&actor, "epochs", 60000)
        .await
        .unwrap();
    let bounds = McpClientLimits {
        pending_requests: 1,
        ..Default::default()
    };
    let config = Arc::new(
        McpClientConfig::new(bounds, Default::default(), None)
            .unwrap()
            .with_persistence(persistence),
    );
    let stop = Arc::new(McpCancellation::new());
    let (dispatcher, _) = mpsc::channel(1);
    let executors = workers::Executors::launch(&config, stop.clone()).unwrap();
    let supervisor = Supervisor {
        registry: Registry::default(),
        config,
        executors,
        stop,
        epochs: Arc::new(AtomicU64::new(1)),
        dispatcher,
    };
    (supervisor, owner, db)
}

#[actix::test]
async fn cancellation_before_admission_opens_no_epoch_and_lost_start_closes_its_epoch() {
    let (supervisor, owner, db) = fixture().await;
    let request = opening(&owner);
    request.lifetime.cancel();
    assert_eq!(
        supervisor.open(request).await.err().unwrap().code(),
        FailureCode::Cancelled
    );
    supervisor.stop.cancel();
    assert_eq!(
        supervisor.open(opening(&owner)).await.err().unwrap().code(),
        FailureCode::Cancelled
    );
    let events = || db.mcp_journal(&owner, 0, 32);
    assert!(
        !events()
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "session_opened")
    );
    let request = opening(&owner);
    let digest = request.server.digest(&request.limits).unwrap();
    let failed = supervisor
        .initialize(request, digest, supervisor.stop.clone())
        .await;
    assert_eq!(failed.err().unwrap().code(), FailureCode::Cancelled);
    let journal = events().await.unwrap();
    let opened = journal.iter().find(|e| e.kind == "session_opened").unwrap();
    let Value::Text(id) = &opened.payload else {
        panic!()
    };
    let session = db.mcp_session(&owner, id.parse().unwrap()).await.unwrap();
    assert!(session.closed);
    assert_eq!(session.server, digest);
    assert!(supervisor.registry.lock().unwrap().wires.is_empty());
}

#[actix::test]
async fn a_wire_counts_against_capacity_until_transport_cleanup_finishes() {
    let (supervisor, owner, _) = fixture().await;
    let start = || supervisor.start(opening(&owner), Arc::new(McpCancellation::new()), None);
    let first = start().unwrap();
    first.stop.cancel();
    assert_eq!(start().err().unwrap().code(), FailureCode::McpTransport);
    first.close().await;
    let next = start().unwrap();
    next.close().await;
    supervisor.stop.cancel();
}
