use super::*;

#[actix::test]
async fn changed_claim_fields_cannot_settle_either_of_two_uncertain_operations() {
    let f = Fixture::new().await;
    let a = f.start(URI).await;
    let b = f.start("test://b").await;
    let other = f.store.open_mcp_epoch(&f.owner, SERVER, 10).await.unwrap();
    for (altered, error) in [
        (
            McpSubscriptionOperation {
                generation: a.generation + 1,
                ..a.clone()
            },
            StoreError::Fenced,
        ),
        (
            McpSubscriptionOperation {
                session: other.id,
                ..a.clone()
            },
            StoreError::Fenced,
        ),
        (
            McpSubscriptionOperation {
                subscription: b.subscription,
                ..a.clone()
            },
            StoreError::Corrupt,
        ),
        (
            McpSubscriptionOperation {
                action: McpSubscriptionAction::Unsubscribe,
                ..a.clone()
            },
            StoreError::Corrupt,
        ),
    ] {
        assert_eq!(
            f.store
                .settle_mcp_subscription(&f.owner, &altered, Acknowledged, 10)
                .await
                .err(),
            Some(error)
        );
        assert_eq!(f.read().await.unwrap().operation(), Some(a.id()));
    }
    for operation in [a, b] {
        let record = f
            .store
            .settle_mcp_subscription(&f.owner, &operation, Acknowledged, 10)
            .await
            .unwrap();
        assert!(record.converged());
        assert_eq!(record.state(), McpSubscriptionState::Active);
    }
}

#[actix::test]
async fn inconsistent_subscription_heads_block_both_inspection_and_acknowledgement() {
    let f = Fixture::new().await;
    let operation = f.start(URI).await;
    let original = f.read().await.unwrap();
    f.start("test://b").await;
    let change = |assignment: &'static str| {
        f.store.connection.call(move |db| {
            db.execute_batch(&format!(
                "PRAGMA ignore_check_constraints=ON;
                 UPDATE mcp_resource_subscriptions SET {assignment} WHERE uri='test://a';
                 PRAGMA ignore_check_constraints=OFF"
            ))
        })
    };
    for assignment in [
        "uri='changed'",
        "revision=0",
        "generation=0",
        "generation=2",
        "state='active'",
        "operation_id=NULL",
        "operation_id=(SELECT operation_id FROM mcp_resource_subscriptions WHERE uri='test://b')",
    ] {
        change(assignment).await.unwrap();
        assert!(
            matches!(f.read().await, Err(StoreError::Corrupt)),
            "{assignment}"
        );
        assert!(matches!(
            f.store
                .settle_mcp_subscription(&f.owner, &operation, Acknowledged, 10)
                .await,
            Err(StoreError::Corrupt)
        ));
        let revision = original.revision();
        let subscription = original.id().to_string();
        let id = operation.id().to_string();
        f.store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE mcp_resource_subscriptions SET uri=?1,revision=?2,generation=1,
                 state='uncertain',operation_id=?3 WHERE subscription_id=?4",
                    params![URI, revision, id, subscription],
                )
            })
            .await
            .unwrap();
        assert_eq!(f.read().await.unwrap().operation(), Some(operation.id()));
    }
    assert!(
        f.store
            .settle_mcp_subscription(&f.owner, &operation, Acknowledged, 10)
            .await
            .unwrap()
            .converged()
    );
}
