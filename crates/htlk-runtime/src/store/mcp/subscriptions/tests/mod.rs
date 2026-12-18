use super::*;
use McpSubscriptionClaim::{Dispatch, Retained};
use McpSubscriptionOutcome::{Acknowledged, NotSent};
mod integrity;
mod quotas;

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
async fn only_committed_consumer_changes_advance_revision_and_journal_identity() {
    let mut f = Fixture::new().await;
    f.store.config.limits.max_document_bytes = 65536;
    let set = async |server, bytes| {
        let intent = McpSubscriptionIntent::new(
            f.session,
            server,
            URI.into(),
            "first".into(),
            true,
            &Limits::default(),
        )
        .unwrap();
        let limits = McpSubscriptionLimits::new(8, 16, 32, bytes, 4).unwrap();
        f.store
            .set_mcp_subscription_intent(&f.owner, intent, limits, 10)
            .await
    };
    assert_eq!(set(SERVER, 65537).await.err(), Some(StoreError::Invalid));
    assert_eq!(
        set(Digest::from_bytes([8; 32]), 65536).await.err(),
        Some(StoreError::Fenced)
    );
    let Dispatch { record, .. } = set(SERVER, 65536).await.unwrap() else {
        panic!()
    };
    assert_eq!(record.gap_count(), 0);
    let debug = format!("{record:?}");
    assert!(debug.contains("revision") && !debug.contains(URI));
    let Retained(same) = f.set(URI, "first", true).await else {
        panic!()
    };
    assert_eq!(same.revision(), record.revision());
    let Retained(next) = f.set(URI, "second", true).await else {
        panic!()
    };
    assert_eq!(next.revision(), record.revision() + 1);
    let events = f.store.mcp_journal(&f.owner, 0, 16).await.unwrap();
    let changes: Vec<_> = events
        .iter()
        .filter(|e| e.kind.starts_with("subscription_"))
        .collect();
    assert_eq!(
        changes.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        [
            "subscription_desire_changed",
            "subscription_intent",
            "subscription_desire_changed"
        ]
    );
    for event in changes {
        assert_eq!(event.payload, Value::Text(record.id().to_string()));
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
async fn another_live_session_cannot_restore_or_unsubscribe_the_original_session() {
    let mut f = Fixture::new().await;
    let operation = f.start(URI).await;
    let active = f
        .store
        .settle_mcp_subscription(&f.owner, &operation, Acknowledged, 10)
        .await
        .unwrap();
    let original = f.session;
    f.session = f
        .store
        .open_mcp_epoch(&f.owner, SERVER, 10)
        .await
        .unwrap()
        .id;
    let restore = McpSubscriptionRestore {
        id: active.id(),
        previous_session: original,
        session: f.session,
    };
    assert!(matches!(
        f.store
            .restore_mcp_subscription(&f.owner, restore, budget(), 10)
            .await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(f.read().await.unwrap().revision(), active.revision());
    let Retained(record) = f.set(URI, "first", false).await else {
        panic!("a different epoch dispatched an unsubscribe")
    };
    assert_eq!(record.state(), McpSubscriptionState::Active);
    assert_eq!(record.desired_consumers(), 0);
    f.session = original;
    let Dispatch { operation, .. } = f.set(URI, "first", false).await else {
        panic!()
    };
    assert_eq!(operation.action(), McpSubscriptionAction::Unsubscribe);
    assert_eq!(operation.session(), original);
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
    let wrong = McpSubscriptionRestore {
        id: gap.id(),
        previous_session: Digest::from_bytes([77; 32]),
        session: f.session,
    };
    assert!(matches!(
        f.store
            .restore_mcp_subscription(&f.owner, wrong, budget(), 10)
            .await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(f.read().await.unwrap().revision(), gap.revision());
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
