use super::*;

impl Run {
    pub(super) async fn alter(&self, sql: &'static str) {
        let changed = self
            .db
            .connection
            .call(move |db| db.execute(sql, []))
            .await
            .unwrap();
        assert_eq!(changed, 1);
    }
}

#[actix::test]
async fn stale_registration_and_expiry_cannot_allocate_an_epoch_or_fence_the_current_owner() {
    let r = Run::new(|_| {}).await;
    let server = hash_bytes(b"server");
    let existing = r.db.mcp_session(&r.owner, r.session).await.unwrap();
    let future = McpOwner::new(
        r.owner.host().clone(),
        r.owner.scope().clone(),
        2,
        &Limits::default(),
    )
    .unwrap();
    for (owner, now) in [(&future, 4), (&r.owner, 100)] {
        assert_eq!(
            r.db.open_mcp_epoch(owner, server, now).await.unwrap_err(),
            StoreError::Fenced
        );
    }
    r.db.validate_mcp_owner(&r.owner, 99).await.unwrap();
    let next = r.db.open_mcp_epoch(&r.owner, server, 99).await.unwrap();
    assert_eq!(next.epoch, existing.epoch + 1);
    let successor =
        r.db.acquire(&r.origin.run_id, "replacement".into(), 100, 200)
            .await
            .unwrap();
    assert_eq!(successor.fence(), future.generation());
    assert_eq!(
        r.db.validate_mcp_owner(&r.owner, 101).await,
        Err(StoreError::Fenced)
    );
    let current = r.db.open_mcp_epoch(&future, server, 102).await.unwrap();
    assert_eq!(current.generation, successor.fence());
    assert_eq!(
        r.db.mcp_session(&future, r.session)
            .await
            .unwrap()
            .generation,
        1
    );
}

#[actix::test]
async fn owner_key_alone_cannot_override_conflicting_identity_or_a_newer_generation() {
    let r = Run::new(|_| {}).await;
    for sql in [
        "UPDATE mcp_owners SET principal='other'",
        "UPDATE mcp_owners SET principal='principal',name='foreign'",
        "UPDATE mcp_owners SET name='callbacks',generation=2",
    ] {
        r.alter(sql).await;
        assert_eq!(
            r.db.validate_mcp_owner(&r.owner, 4).await,
            Err(StoreError::Fenced)
        );
    }
    assert_eq!(
        r.db.open_mcp_epoch(&r.owner, hash_bytes(b"server"), 5)
            .await
            .unwrap_err(),
        StoreError::Fenced
    );
    r.alter("UPDATE mcp_owners SET generation=1").await;
    r.db.validate_mcp_owner(&r.owner, 6).await.unwrap();
}
