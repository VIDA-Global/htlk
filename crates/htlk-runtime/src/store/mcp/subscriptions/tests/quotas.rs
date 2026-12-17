use super::*;

#[actix::test]
async fn failed_operation_reservations_roll_back_desire_history_and_revision_together() {
    let f = Fixture::new().await;
    let key = "π";
    let first = 512 + URI.len() + 128 + key.len() + 512;
    let set = async |subscriber: &str, desired, operations, bytes| {
        let intent = McpSubscriptionIntent::new(
            f.session,
            SERVER,
            URI.into(),
            subscriber.into(),
            desired,
            &Limits::default(),
        )
        .unwrap();
        let limits = McpSubscriptionLimits::new(1, 1, operations, bytes, 1).unwrap();
        f.store
            .set_mcp_subscription_intent(&f.owner, intent, limits, 10)
            .await
    };
    let facts = async || f.store.mcp_journal(&f.owner, 0, 32).await.unwrap().len();
    let before = facts().await;
    assert_eq!(
        set(key, true, 1, first - 1).await.err(),
        Some(StoreError::Budget)
    );
    assert_eq!(f.read().await.err(), Some(StoreError::Missing));
    assert_eq!(facts().await, before);
    let Dispatch { operation, .. } = set(key, true, 1, first).await.unwrap() else {
        panic!()
    };
    let active = f
        .store
        .settle_mcp_subscription(&f.owner, &operation, Acknowledged, 10)
        .await
        .unwrap();
    let settled = facts().await;
    for (subscriber, desired, operations, bytes) in [
        ("second", true, 2, 65536),
        (key, false, 1, 65536),
        (key, false, 2, first + 511),
    ] {
        assert_eq!(
            set(subscriber, desired, operations, bytes).await.err(),
            Some(StoreError::Budget)
        );
        let current = f.read().await.unwrap();
        assert_eq!(current.revision(), active.revision());
        assert_eq!(current.desired_consumers(), 1);
        assert!(current.converged());
        assert_eq!(facts().await, settled);
    }
    let Dispatch { operation, .. } = set(key, false, 2, first + 512).await.unwrap() else {
        panic!()
    };
    assert_eq!(operation.action(), McpSubscriptionAction::Unsubscribe);
}
