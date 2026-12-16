use super::*;

#[actix::test]
async fn renewal_preserves_the_clock_floor_generation_and_exclusive_expiry() {
    let path = Database::new();
    let first = SqliteStore::open(&path.0, StoreConfig::default())
        .await
        .unwrap();
    let second = SqliteStore::open(&path.0, StoreConfig::default())
        .await
        .unwrap();
    let actor = host("principal");
    let acquire = |now, end| second.acquire_mcp_owner(&actor, "operations", now, end);
    let owner = acquire(10, 50).await.unwrap();
    first.renew_mcp_owner(&owner, 30, 80).await.unwrap();
    for expiry in [30, 79] {
        assert_eq!(
            second.renew_mcp_owner(&owner, 20, expiry).await,
            Err(StoreError::Invalid)
        );
    }
    second.renew_mcp_owner(&owner, 31, 80).await.unwrap();
    assert_eq!(acquire(79, 90).await.unwrap_err(), StoreError::Fenced);
    first.validate_mcp_owner(&owner, 79).await.unwrap();
    assert_eq!(
        first.validate_mcp_owner(&owner, 80).await,
        Err(StoreError::Fenced)
    );
    let next = acquire(80, 110).await.unwrap();
    assert_eq!(next.generation(), owner.generation() + 1);
    assert_eq!(
        first.renew_mcp_owner(&owner, 81, 200).await,
        Err(StoreError::Fenced)
    );
    first.release_mcp_owner(&next, 95).await.unwrap();
    assert_eq!(acquire(90, 95).await.unwrap_err(), StoreError::Invalid);
    assert_eq!(
        acquire(95, 130).await.unwrap().generation(),
        next.generation() + 1
    );
    first.close().await.unwrap();
    second.close().await.unwrap();
}

#[actix::test]
async fn exact_late_replay_merges_protection_at_capacity_without_settling_or_refunding_work() {
    let config = StoreConfig {
        max_page_size: 2,
        ..Default::default()
    };
    let max = config.limits.max_document_bytes / 8;
    let db = SqliteStore::in_memory(config).await.unwrap();
    let owner = db
        .acquire_mcp_owner(&host("principal"), "work", 1, 100)
        .await
        .unwrap();
    let session = db
        .open_mcp_epoch(&owner, hash_bytes(b"peer"), 2)
        .await
        .unwrap();
    let ingress = McpInteractionIngress {
        session: session.id,
        request: request("1"),
        labels: labels("request"),
        deadline_ms: 50,
        now_ms: 3,
        maximum_records: 8,
    };
    let id = db
        .receive_mcp_interaction(&owner, ingress)
        .await
        .unwrap()
        .id;
    db.begin_mcp_work(&owner, id, 4, 8, 2).await.unwrap();
    db.cancel_mcp_work(&owner, id, 5).await.unwrap();
    let save = |reply, label, usage, count| {
        db.retain_mcp_late_reply(
            &owner,
            id,
            McpLateEvidence {
                reply,
                labels: labels(label),
                work_delivery: McpWorkDelivery::Completed,
                usage: Some(Value::Integer(usage)),
            },
            count,
        )
    };
    for count in [0, 3] {
        assert_eq!(
            save(reply("1"), "invalid", 1, count).await,
            Err(StoreError::Invalid)
        );
    }
    assert_eq!(
        save(vec![0; max + 1], "invalid", 1, 1).await,
        Err(StoreError::Invalid)
    );
    let digest = save(reply("1"), "first", 1, 1).await.unwrap();
    assert_eq!(save(reply("1"), "second", 1, 1).await.unwrap(), digest);
    assert_eq!(
        save(reply("1"), "invalid", 2, 1).await,
        Err(StoreError::Invalid)
    );
    let page = db.mcp_late_replies(&owner, id, None, 2).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].labels.as_slice(), &["first", "request", "second"]);
    assert_eq!(page[0].reply, reply("1"));
    assert_eq!(page[0].usage, Some(Value::Integer(1)));
    let before = db.mcp_interaction(&owner, id).await.unwrap();
    assert!(before.outstanding && before.reply.is_none());
    assert_eq!(before.state, McpWorkState::Cancelled);
    let settled = db.settle_mcp_work(&owner, id, digest, 6).await.unwrap();
    assert_eq!(settled.state, McpWorkState::Cancelled);
    assert_eq!(
        db.mcp_owner_usage(&owner).await.unwrap(),
        McpOwnerUsage {
            calls_spent: 1,
            outstanding: 0
        }
    );
}
