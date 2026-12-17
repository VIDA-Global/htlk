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
async fn registry_reuses_live_slots_but_never_revives_a_superseded_generation() {
    let (supervisor, owner, _) = fixture().await;
    let limits = &Limits::default();
    let make =
        |scope, generation| McpOwner::new(owner.host().clone(), scope, generation, limits).unwrap();
    let next = make(owner.scope().clone(), owner.generation() + 1);
    let other = make(McpOwnerScope::Host("other".into()), next.generation() + 1);
    let enter = |request: &Opening| {
        let key = (
            request.owner.key(),
            request.owner.generation(),
            request.server.digest(limits).unwrap(),
        );
        supervisor.entry(key, request)
    };
    let request = opening(&owner);
    let (first, created) = enter(&request).unwrap();
    assert!(created);
    let (same, created) = enter(&request).unwrap();
    assert!(!created && Arc::ptr_eq(&same.slot, &first.slot));
    assert_eq!(
        enter(&opening(&other)).err().unwrap().code(),
        FailureCode::McpTransport
    );
    assert!(!first.stop.is_cancelled());
    let (replacement, created) = enter(&opening(&next)).unwrap();
    assert!(created && first.stop.is_cancelled());
    assert!(!first.lifetime.is_cancelled());
    assert_eq!(enter(&request).err().unwrap().code(), FailureCode::Fenced);
    replacement.stop.cancel();
    let (_, created) = enter(&opening(&next)).unwrap();
    assert!(created);
    supervisor.stop.cancel();
}

#[actix::test]
async fn a_failed_run_slot_stays_sticky_only_for_its_original_lifetime() {
    let (supervisor, owner, _) = fixture().await;
    let limits = &Limits::default();
    let run = RunId::new("sticky".into(), limits).unwrap();
    let owner = McpOwner::new(owner.host().clone(), McpOwnerScope::Run(run), 1, limits).unwrap();
    let request = opening(&owner);
    let key = (owner.key(), 1, request.server.digest(limits).unwrap());
    let (slot, _) = supervisor.entry(key, &request).unwrap();
    slot.stop.cancel();
    let (same, created) = supervisor.entry(key, &opening(&owner)).unwrap();
    assert!(!created && Arc::ptr_eq(&slot.slot, &same.slot));
    request.lifetime.cancel();
    let (fresh, created) = supervisor.entry(key, &opening(&owner)).unwrap();
    assert!(created && !fresh.stop.is_cancelled());
    assert!(!Arc::ptr_eq(&fresh.slot, &slot.slot));
    supervisor.stop.cancel();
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
