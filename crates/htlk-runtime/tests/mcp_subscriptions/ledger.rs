use super::*;

#[test]
fn subscription_identity_is_bounded_in_encoded_bytes_and_counts_are_finite() {
    let new = McpSubscriptionLimits::new;
    assert_eq!(new(1, 1, 1, 1, 1).unwrap().transitions(), 1);
    new(65536, 65536, 65536, isize::MAX as usize, 65536).unwrap();
    for n in [0, 65537] {
        for bad in [
            new(n, 1, 1, 1, 1),
            new(1, n, 1, 1, 1),
            new(1, 1, n, 1, 1),
            new(1, 1, 1, 1, n),
        ] {
            assert!(matches!(bad, Err(StoreError::Invalid)));
        }
    }
    for bytes in [0, usize::MAX] {
        assert!(matches!(new(1, 1, 1, bytes, 1), Err(StoreError::Invalid)));
    }
    let limits = Limits {
        max_document_bytes: 1024,
        ..Default::default()
    };
    let make = |uri: &str, key: &str| {
        McpSubscriptionIntent::new(
            hash_bytes(b"s"),
            hash_bytes(b"server"),
            uri.into(),
            key.into(),
            true,
            &limits,
        )
    };
    let exact = "é".repeat(64);
    let long = format!("{exact}a");
    make(&exact, &exact).unwrap();
    for invalid in ["", &long] {
        assert!(matches!(
            make("test://resource", invalid),
            Err(StoreError::Invalid)
        ));
        assert!(matches!(make(invalid, "reader"), Err(StoreError::Invalid)));
    }
}

#[actix::test]
async fn resource_ceiling_rolls_back_the_new_desire_and_replayed_ack_is_read_only() {
    let f = Fixture::new().await;
    let server = server().digest(&Limits::default()).unwrap();
    let epoch = f.store.open_mcp_epoch(&f.owner, server, 10).await.unwrap();
    let set = |uri: &str, budget| {
        let request = McpSubscriptionIntent::new(
            epoch.id,
            server,
            uri.into(),
            "reader".into(),
            true,
            &Limits::default(),
        )
        .unwrap();
        f.store
            .set_mcp_subscription_intent(&f.owner, request, budget, 10)
    };
    let excessive =
        McpSubscriptionLimits::new(1, 2, 2, Limits::default().max_document_bytes + 1, 2).unwrap();
    assert!(matches!(
        set("test://first", excessive).await,
        Err(StoreError::Invalid)
    ));
    let single = McpSubscriptionLimits::new(1, 2, 2, 65536, 2).unwrap();
    let op = dispatched(set("test://first", single).await.unwrap());
    assert!(matches!(
        set("test://second", single).await,
        Err(StoreError::Budget)
    ));
    let settle = || {
        f.store
            .settle_mcp_subscription(&f.owner, &op, McpSubscriptionOutcome::Acknowledged, 11)
    };
    let saved = settle().await.unwrap();
    assert!(saved.converged());
    assert_eq!(settle().await.unwrap().revision(), saved.revision());
    for n in [0, usize::MAX] {
        assert!(matches!(
            f.store.mcp_subscriptions(&f.owner, None, n, 12).await,
            Err(StoreError::Invalid)
        ));
    }
    let page = f
        .store
        .mcp_subscriptions(&f.owner, None, 2, 12)
        .await
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].uri(), "test://first");
    assert_eq!(page[0].revision(), saved.revision());
}

#[actix::test]
async fn restoration_only_moves_forward_and_requires_an_explicit_gap() {
    let f = Fixture::new().await;
    let server = server().digest(&Limits::default()).unwrap();
    let open = || f.store.open_mcp_epoch(&f.owner, server, 10);
    let older = open().await.unwrap();
    let current = open().await.unwrap();
    let set = |session, key: &str| {
        f.store.set_mcp_subscription_intent(
            &f.owner,
            intent(session, server, key, true),
            budget(),
            10,
        )
    };
    let op = dispatched(set(current.id, "a").await.unwrap());
    let saved = f
        .store
        .settle_mcp_subscription(&f.owner, &op, McpSubscriptionOutcome::Acknowledged, 10)
        .await
        .unwrap();
    let restore = |session| {
        f.store.restore_mcp_subscription(
            &f.owner,
            McpSubscriptionRestore {
                id: saved.id(),
                previous_session: current.id,
                session,
            },
            budget(),
            10,
        )
    };
    assert!(matches!(
        restore(current.id).await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(restore(older.id).await, Err(StoreError::Conflict)));
    f.store
        .close_mcp_epoch(&f.owner, current.id, 10)
        .await
        .unwrap();
    assert!(matches!(restore(older.id).await, Err(StoreError::Fenced)));
    let next = open().await.unwrap();
    let McpSubscriptionClaim::Retained(gap) = set(next.id, "b").await.unwrap() else {
        panic!("implicit restoration")
    };
    assert_eq!(gap.state(), McpSubscriptionState::Gap);
    assert_eq!(gap.desired_consumers(), 2);
    assert_eq!(gap.session(), current.id);
    let fresh = dispatched(restore(next.id).await.unwrap());
    assert_eq!(fresh.session(), next.id);
    assert_ne!(fresh.id(), op.id());
}
