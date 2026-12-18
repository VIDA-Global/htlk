use super::*;

#[actix::test]
async fn an_empty_interaction_identity_cannot_hide_before_the_first_recovery_page() {
    let r = Run::new(|_| {}).await;
    let run = &r.origin.run_id;
    r.db.validate_run_mcp_interactions(run).await.unwrap();
    r.sample().await.unwrap();
    r.db.validate_run_mcp_interactions(run).await.unwrap();
    let changed =
        r.db.connection
            .call(|db| {
                db.execute_batch("PRAGMA foreign_keys=OFF")?;
                db.execute("UPDATE mcp_interactions SET interaction_id=''", [])
            })
            .await
            .unwrap();
    assert_eq!(changed, 1);
    assert_eq!(
        r.db.validate_run_mcp_interactions(run).await,
        Err(StoreError::Corrupt)
    );
}

#[actix::test]
async fn byte_bounded_pages_resume_before_the_first_unselected_event() {
    let mut r = Run::new(|_| {}).await;
    r.sample().await.unwrap();
    r.db.config.max_page_size = 32;
    let all = r.db.mcp_journal(&r.owner, 0, 32).await.unwrap();
    let [first, second, ..] = all.as_slice() else {
        panic!("expected epoch and interaction")
    };
    assert!(matches!(
        r.db.mcp_journal(&r.owner, -1, 1).await,
        Err(StoreError::Invalid)
    ));
    let charge = |entry: &McpJournalFact| {
        128 + entry.kind.len()
            + cbor::encode(&entry.payload, &Limits::default())
                .unwrap()
                .len()
    };
    r.db.config.limits.max_document_bytes = charge(first) + charge(second);
    let both = r.db.mcp_journal(&r.owner, 0, 32).await.unwrap();
    assert_eq!(both.len(), 2);
    r.db.config.limits.max_document_bytes -= 1;
    let page = r.db.mcp_journal(&r.owner, 0, 32).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].sequence, first.sequence);
    let next =
        r.db.mcp_journal(&r.owner, page[0].sequence, 32)
            .await
            .unwrap();
    assert_eq!(next[0].sequence, second.sequence);
    assert_eq!(next[0].payload, second.payload);
    r.db.config.limits.max_document_bytes = charge(first) - 1;
    assert!(matches!(
        r.db.mcp_journal(&r.owner, 0, 32).await,
        Err(StoreError::Invalid)
    ));
}
