use super::*;

#[test]
fn subscription_ceilings_bound_each_inventory_independently_of_bytes() {
    let admit = |r, c, o, b, t| McpSubscriptionLimits::with_ceiling(r, c, o, b, t, 3);
    assert_eq!(admit(3, 3, 3, 4096, 3).unwrap().transitions(), 3);
    for (r, c, o, b, t) in [
        (4, 1, 1, 1, 1),
        (1, 4, 1, 1, 1),
        (1, 1, 4, 1, 1),
        (1, 1, 1, 1, 4),
        (1, 0, 1, 1, 1),
        (1, 1, 1, 0, 1),
        (1, 1, 1, usize::MAX, 1),
    ] {
        assert!(admit(r, c, o, b, t).is_err());
    }
    assert!(McpSubscriptionLimits::with_ceiling(1, 65537, 1, 1, 1, 65537).is_err());
    McpSubscriptionLimits::with_ceiling(1, 65536, 1, isize::MAX as usize, 1, 65537).unwrap();
}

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
