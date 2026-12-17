use super::*;
use McpSubscriptionClaim::{Dispatch, Retained};
use McpSubscriptionOutcome::{Acknowledged, NotSent};
mod integrity;

const SERVER: Digest = Digest::from_bytes([9; 32]);
const URI: &str = "test://a";
fn budget() -> McpSubscriptionLimits {
    McpSubscriptionLimits::new(8, 16, 32, 65536, 4).unwrap()
}
struct Fixture {
    store: SqliteStore,
    owner: McpOwner,
    session: Digest,
}
impl Fixture {
    async fn new() -> Self {
        let store = SqliteStore::in_memory(Default::default()).await.unwrap();
        let actor = HostContext::new("alice".into(), &Limits::default()).unwrap();
        let owner = store
            .acquire_mcp_owner(&actor, "observer", 1, 1000)
            .await
            .unwrap();
        let session = store.open_mcp_epoch(&owner, SERVER, 2).await.unwrap().id;
        Self {
            store,
            owner,
            session,
        }
    }
    async fn set(&self, uri: &str, key: &str, desired: bool) -> McpSubscriptionClaim {
        let intent = McpSubscriptionIntent::new(
            self.session,
            SERVER,
            uri.into(),
            key.into(),
            desired,
            &Limits::default(),
        )
        .unwrap();
        self.store
            .set_mcp_subscription_intent(&self.owner, intent, budget(), 10)
            .await
            .unwrap()
    }
    async fn start(&self, uri: &str) -> McpSubscriptionOperation {
        let Dispatch { record, operation } = self.set(uri, "first", true).await else {
            panic!()
        };
        assert_eq!(record.operation(), Some(operation.id()));
        assert_eq!(record.desired_consumers(), 1);
        assert_eq!(operation.action(), McpSubscriptionAction::Subscribe);
        operation
    }
    async fn read(&self) -> Result<McpStoredSubscription, StoreError> {
        self.store
            .mcp_subscription(&self.owner, SERVER, URI, 10)
            .await?
            .ok_or(StoreError::Missing)
    }
}

#[test]
fn subscription_keys_are_nonempty_and_independently_bounded_in_utf8_bytes() {
    let limits = Limits {
        max_document_bytes: 64,
        ..Default::default()
    };
    let intent = |uri: &str, key: &str| {
        McpSubscriptionIntent::new(SERVER, SERVER, uri.into(), key.into(), true, &limits)
    };
    intent(URI, "éééé").unwrap();
    for (uri, key) in [("", "one"), (URI, ""), ("test://ab", "one"), (URI, "ééééx")] {
        assert!(matches!(intent(uri, key), Err(StoreError::Invalid)));
    }
}

#[actix::test]
async fn only_the_last_release_can_dispatch_an_unsubscribe() {
    let f = Fixture::new().await;
    let subscribe = f.start(URI).await;
    for (key, desired, count) in [("first", true, 1), ("second", true, 2), ("first", false, 1)] {
        let Retained(record) = f.set(URI, key, desired).await else {
            panic!()
        };
        assert_eq!(record.desired_consumers(), count);
        assert_eq!(record.operation(), Some(subscribe.id()));
    }
    let active = f
        .store
        .settle_mcp_subscription(&f.owner, &subscribe, Acknowledged, 10)
        .await
        .unwrap();
    assert!(active.converged());
    let Dispatch { operation, .. } = f.set(URI, "second", false).await else {
        panic!()
    };
    assert_eq!(operation.action(), McpSubscriptionAction::Unsubscribe);
    let retry = f
        .store
        .settle_mcp_subscription(&f.owner, &operation, NotSent, 10)
        .await
        .unwrap();
    assert_eq!(retry.state(), McpSubscriptionState::Active);
    assert!(!retry.converged());
    let Dispatch {
        operation: again, ..
    } = f
        .store
        .claim_mcp_subscription(&f.owner, f.session, retry.id(), budget(), 10)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_ne!(operation.id(), again.id());
    let inactive = f
        .store
        .settle_mcp_subscription(&f.owner, &again, Acknowledged, 10)
        .await
        .unwrap();
    assert!(inactive.converged());
    assert_eq!(inactive.desired_consumers(), 0);
    assert_eq!(inactive.state(), McpSubscriptionState::Inactive);
}

#[actix::test]
async fn byte_limited_pages_resume_after_whole_subscriptions_only() {
    let f = Fixture::new().await;
    f.start(URI).await;
    f.start("test://b").await;
    let mut reader = f.store.clone();
    reader.config.limits.max_document_bytes = 519;
    assert!(matches!(
        reader.mcp_subscriptions(&f.owner, None, 2, 10).await,
        Err(StoreError::Invalid)
    ));
    reader.config.limits.max_document_bytes = 520;
    let first = reader
        .mcp_subscriptions(&f.owner, None, 2, 10)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    let second = reader
        .mcp_subscriptions(&f.owner, Some(first[0].id()), 2, 10)
        .await
        .unwrap();
    assert_eq!(second.len(), 1);
    assert!(first[0].id() < second[0].id());
    assert_ne!(first[0].uri(), second[0].uri());
}

#[actix::test]
async fn reopening_preserves_desire_but_only_explicit_restoration_can_dispatch() {
    let mut f = Fixture::new().await;
    let old = f.start(URI).await;
    let previous_session = f.session;
    f.store
        .close_mcp_epoch(&f.owner, previous_session, 10)
        .await
        .unwrap();
    f.session = f
        .store
        .open_mcp_epoch(&f.owner, SERVER, 10)
        .await
        .unwrap()
        .id;
    let Retained(gap) = f.set(URI, "second", true).await else {
        panic!()
    };
    assert_eq!(gap.state(), McpSubscriptionState::Gap);
    assert_eq!(gap.desired_consumers(), 2);
    assert_eq!(gap.operation(), Some(old.id()));
    let restore = McpSubscriptionRestore {
        id: gap.id(),
        previous_session,
        session: f.session,
    };
    let Dispatch { record, operation } = f
        .store
        .restore_mcp_subscription(&f.owner, restore, budget(), 10)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(record.gap_count(), 1);
    assert_eq!(operation.session(), f.session);
    assert_ne!(operation.id(), old.id());
    assert!(matches!(
        f.store
            .settle_mcp_subscription(&f.owner, &old, Acknowledged, 10)
            .await,
        Err(StoreError::Fenced)
    ));
    let active = f
        .store
        .settle_mcp_subscription(&f.owner, &operation, Acknowledged, 10)
        .await
        .unwrap();
    assert!(active.converged());
    assert_eq!(active.desired_consumers(), 2);
    assert_eq!(active.gap_count(), 1);
}
