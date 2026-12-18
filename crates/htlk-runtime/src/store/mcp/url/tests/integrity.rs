use super::*;

#[actix::test]
async fn url_inspection_checks_both_request_identities_and_requires_complete_consent_evidence() {
    for change in [
        "UPDATE mcp_url_interactions SET params_digest=server_digest",
        "UPDATE mcp_url_interactions SET url_id=server_digest",
        "UPDATE mcp_url_interactions SET result_digest=params_digest",
        "UPDATE mcp_url_interactions SET consent='accept'",
    ] {
        let f = Fixture::new().await;
        let original = f.require(50).await.unwrap();
        assert_eq!(f.inspect(original).await.consent, McpUrlConsent::Pending);
        let id: String = f
            .store
            .connection
            .call(move |db| {
                db.execute_batch("PRAGMA ignore_check_constraints=ON; PRAGMA foreign_keys=OFF")?;
                db.execute(change, [])?;
                db.query_row("SELECT url_id FROM mcp_url_interactions", [], |row| {
                    row.get(0)
                })
            })
            .await
            .unwrap();
        let result = f
            .store
            .mcp_url_interaction(&f.owner, SERVER, f.session, id.parse().unwrap())
            .await;
        assert!(matches!(result, Err(StoreError::Corrupt)), "{change}");
    }
}

#[actix::test]
async fn reusing_an_elicitation_id_cannot_retarget_the_url_or_extend_its_deadline() {
    let f = Fixture::new().await;
    let id = f.require(50).await.unwrap();
    let changed = PARAMS.replace("/visit", "/elsewhere");
    let read = || {
        f.store
            .mcp_url_required_error(&f.owner, SERVER, f.session, McpRequestId::Integer(2))
    };
    assert_eq!(
        f.require_for(2, &changed, 100).await,
        Err(StoreError::IdempotencyConflict)
    );
    assert!(matches!(read().await, Err(StoreError::Missing)));
    assert_eq!(f.require_for(2, PARAMS, 100).await.unwrap(), id);
    assert_eq!(read().await.unwrap().interactions, [id]);
    let saved = f.inspect(id).await;
    assert_eq!(saved.deadline_ms, 50);
    assert_eq!(
        f.submit(id, saved.request.params().digest(), "later", "accept", 50)
            .await,
        Err(StoreError::Deadline(FailureCode::Timeout))
    );
}

#[actix::test]
async fn valid_but_unrelated_url_and_consent_rows_do_not_authorize_replay() {
    let f = Fixture::new().await;
    let first = f.require(50).await.unwrap();
    let second = f
        .require_for(2, &PARAMS.replace("visit", "second"), 50)
        .await
        .unwrap();
    let digest = f.inspect(first).await.request.params().digest();
    let submit = || f.submit(first, digest, "accept-key", "accept", 11);
    submit().await.unwrap();
    let other = second.to_string();
    f.store
        .connection
        .call(move |db| {
            db.execute(
                "UPDATE mcp_url_required_links SET url_id=?1 WHERE url_id<>?1",
                [other],
            )?;
            db.execute(
                "UPDATE mcp_url_interactions SET consent='pending',result=NULL,result_digest=NULL",
                [],
            )
        })
        .await
        .unwrap();
    let read = |id| {
        f.store
            .mcp_url_required_error(&f.owner, SERVER, f.session, McpRequestId::Integer(id))
    };
    assert!(matches!(read(1).await, Err(StoreError::Corrupt)));
    assert_eq!(read(2).await.unwrap().interactions, [second]);
    assert_eq!(submit().await, Err(StoreError::Corrupt));
    assert_eq!(f.inspect(first).await.consent, McpUrlConsent::Pending);
}
