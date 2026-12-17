use super::*;
use crate::{
    clock::SystemClock,
    mcp::McpDelivery,
    store::{McpSubscriptionLimits, McpSubscriptionState, SqliteStore},
};

fn token() -> Arc<McpCancellation> {
    Arc::new(McpCancellation::new())
}

fn consumer(name: &str) -> McpSubscriptionConsumer {
    McpSubscriptionConsumer::new("file:///a%2Fb".into(), name.into(), &Limits::default()).unwrap()
}

#[test]
fn cancelled_intent_is_unsent_until_reconciliation_and_only_last_release_dispatches() {
    actix::System::new().block_on(check_dispatch());
}

async fn check_dispatch() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let persistence = McpClientPersistence::new(store, Arc::new(SystemClock));
    let (client, session) = peer(Some(persistence.clone())).await;
    let quota = McpSubscriptionLimits::new(10, 20, 100, 65536, 2).unwrap();
    let host = McpSubscriptionHost::new(persistence, quota);
    let rpc = McpServiceLimits::new(4096, 2000).unwrap();
    let cancelled = token();
    cancelled.cancel();
    let first = host
        .subscribe(&session, &consumer("a"), rpc, cancelled)
        .await
        .unwrap();
    assert_eq!(first.attempted_rpcs(), 0);
    let failure = first.failure().unwrap();
    assert_eq!(failure.delivery(), McpDelivery::NotSent);
    assert!(
        matches!(failure,McpServiceError::Local {failure,..} if failure.code()==FailureCode::Cancelled)
    );
    assert_eq!(first.record().desired_consumers(), 1);
    assert!(!first.record().converged());
    let id = first.record().id();
    let resumed = host.reconcile(&session, id, rpc, token()).await.unwrap();
    assert_eq!(resumed.attempted_rpcs(), 1);
    assert!(resumed.failure().is_none());
    assert_eq!(resumed.record().state(), McpSubscriptionState::Active);
    for (name, count) in [("a", 1), ("b", 2)] {
        let added = host
            .subscribe(&session, &consumer(name), rpc, token())
            .await
            .unwrap();
        assert_eq!(added.attempted_rpcs(), 0);
        assert_eq!(added.record().desired_consumers(), count);
        assert_eq!(added.record().id(), id);
    }
    for (name, calls, count) in [("a", 0, 1), ("b", 1, 0), ("b", 0, 0)] {
        let release = host
            .unsubscribe(&session, &consumer(name), rpc, token())
            .await
            .unwrap();
        assert_eq!(release.attempted_rpcs(), calls);
        assert_eq!(release.record().desired_consumers(), count);
        assert!(release.record().converged());
        assert!(release.failure().is_none());
    }
    session.close().await.unwrap();
    client.shutdown().await.unwrap();
}
