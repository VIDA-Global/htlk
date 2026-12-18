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
    assert_eq!(first.record().generation(), session.owner().generation());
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

async fn barrier(session: &McpClientSession, release: bool) {
    let raw: &[u8] = if release {
        br#"{"release":true}"#
    } else {
        b"{}"
    };
    let params = JsonDocument::new(raw, &Limits::default()).unwrap();
    session
        .request("ping", params, token())
        .await
        .result
        .unwrap()
        .unwrap();
}

#[actix::test]
async fn one_transition_stops_after_an_ack_even_when_the_last_consumer_left_in_flight() {
    let store = SqliteStore::in_memory(Default::default()).await.unwrap();
    let persistence = McpClientPersistence::new(store, Arc::new(SystemClock));
    let (client, session) = peer(Some(persistence.clone())).await;
    let quota = McpSubscriptionLimits::new(10, 20, 100, 65536, 1).unwrap();
    let host = McpSubscriptionHost::new(persistence, quota);
    let rpc = McpServiceLimits::new(4096, 2000).unwrap();
    let consumer =
        McpSubscriptionConsumer::new("file:///held".into(), "ui".into(), &Limits::default())
            .unwrap();
    let pending = host.subscribe(&session, &consumer, rpc, token());
    let remove = async {
        barrier(&session, false).await;
        let removed = host
            .unsubscribe(&session, &consumer, rpc, token())
            .await
            .unwrap();
        assert_eq!(removed.attempted_rpcs(), 0);
        assert_eq!(removed.record().desired_consumers(), 0);
        assert!(removed.record().operation().is_some());
        barrier(&session, true).await;
    };
    let (result, ()) = tokio::join!(pending, remove);
    let acknowledged = result.unwrap();
    assert_eq!(acknowledged.attempted_rpcs(), 1);
    assert!(acknowledged.failure().is_none());
    assert_eq!(acknowledged.record().state(), McpSubscriptionState::Active);
    assert!(!acknowledged.record().converged());
    let settled = host
        .reconcile(&session, acknowledged.record().id(), rpc, token())
        .await
        .unwrap();
    assert_eq!(settled.attempted_rpcs(), 1);
    assert_eq!(settled.record().state(), McpSubscriptionState::Inactive);
    assert!(settled.record().converged());
    session.close().await.unwrap();
    client.shutdown().await.unwrap();
}
