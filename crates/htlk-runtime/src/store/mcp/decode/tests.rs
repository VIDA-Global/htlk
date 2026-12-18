//! Recovery cannot rely on SQL constraints or a previously successful admission.
use super::*;

async fn pending() -> (SqliteStore, McpOwner, McpStoredInteraction) {
    let store = SqliteStore::in_memory(StoreConfig::default())
        .await
        .unwrap();
    let actor = HostContext::new("alice".into(), &Limits::default()).unwrap();
    let owner = store
        .acquire_mcp_owner(&actor, "model", 1, 1000)
        .await
        .unwrap();
    let session = store
        .open_mcp_epoch(&owner, hash_bytes(b"server"), 2)
        .await
        .unwrap();
    let record = store.receive_mcp_interaction(&owner, McpInteractionIngress {
        session: session.id,
        request: br#"{"jsonrpc":"2.0","id":1,"method":"sampling/createMessage","params":{"messages":[],"maxTokens":10}}"#.to_vec(),
        labels: SecurityLabels::default(),
        deadline_ms: 900,
        now_ms: 3,
        maximum_records: 8,
    }).await.unwrap();
    (store, owner, record)
}

async fn reject_damage(store: &SqliteStore, owner: &McpOwner, id: Digest, changes: &[&str]) {
    let original = store.mcp_interaction(owner, id).await.unwrap();
    let usage = store.mcp_owner_usage(owner).await.unwrap();
    for change in changes {
        // Inject one impossible on-disk state in an isolated in-memory database.
        let sql = format!(
            "SAVEPOINT damage; PRAGMA ignore_check_constraints=ON;
            UPDATE mcp_interactions SET {change}; PRAGMA ignore_check_constraints=OFF;"
        );
        store
            .connection
            .call(move |db| db.execute_batch(&sql))
            .await
            .unwrap();
        assert_eq!(
            store.mcp_interaction(owner, id).await.unwrap_err(),
            StoreError::Corrupt,
            "{change}"
        );
        store
            .connection
            .call(|db| db.execute_batch("ROLLBACK TO damage; RELEASE damage;"))
            .await
            .unwrap();
        let restored = store.mcp_interaction(owner, id).await.unwrap();
        assert_eq!(restored.revision, original.revision);
        assert_eq!(restored.state, original.state);
        assert_eq!(restored.request, original.request);
        assert_eq!(store.mcp_owner_usage(owner).await.unwrap(), usage);
    }
}

#[test]
fn stored_callback_requires_exact_wire_identity_and_positive_authority() {
    actix::System::new().block_on(async {
        let (store, owner, record) = pending().await;
        let other = store
            .open_mcp_epoch(&owner, hash_bytes(b"other"), 4)
            .await
            .unwrap();
        let substituted = format!("session_id='{}'", other.id);
        reject_damage(
            &store,
            &owner,
            record.id,
            &[
                "generation=0",
                "revision=0",
                "deadline_ms=0",
                "transport_accepted=1",
                "request_digest='wrong'",
                "raw_digest='wrong'",
                "request=x'00'",
                "origin_invocation='unknown'",
                "state='result'",
                "reply_digest='orphan'",
                "settlement_digest=request_digest",
                &substituted,
            ],
        )
        .await;
    });
}

#[test]
fn invalid_proposals_and_damaged_saved_replies_have_distinct_failure_boundaries() {
    actix::System::new().block_on(async {
        let (store, owner, record) = pending().await;
        let actor = HostContext::new("alice".into(), &Limits::default()).unwrap();
        store
            .begin_mcp_work(&owner, record.id, 4, 8, 2)
            .await
            .unwrap();
        let submission = |reply| McpReplySubmission {
            responder: &actor,
            idempotency_key: "response",
            reply,
            labels: SecurityLabels::default(),
            now_ms: 5,
        };
        let result = store
            .complete_mcp_work(
                &owner,
                record.id,
                submission(record.request.clone()),
                None,
                McpWorkDelivery::Completed,
            )
            .await;
        assert_eq!(result.unwrap_err(), StoreError::Invalid);
        let intent = store.mcp_interaction(&owner, record.id).await.unwrap();
        assert_eq!(intent.state, McpWorkState::Intent);
        assert!(intent.outstanding);
        let reply =
            br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"Provider timeout"}}"#
                .to_vec();
        store
            .complete_mcp_work(
                &owner,
                record.id,
                submission(reply.clone()),
                None,
                McpWorkDelivery::Uncertain,
            )
            .await
            .unwrap();
        reject_damage(
            &store,
            &owner,
            record.id,
            &[
                "reply_digest=raw_digest",
                "reply=request,reply_digest=raw_digest",
                "state='intent'",
                "state='pending'",
                "reply=NULL,reply_digest=NULL",
            ],
        )
        .await;
        let recovered = store.mcp_interaction(&owner, record.id).await.unwrap();
        assert_eq!(recovered.reply, Some(reply));
        assert!(recovered.outstanding);
    });
}

#[test]
fn impossible_work_and_reservation_combinations_cannot_be_recovered() {
    actix::System::new().block_on(async {
        let (store, owner, record) = pending().await;
        reject_damage(
            &store,
            &owner,
            record.id,
            &[
                "call_charged=1",
                "work_delivery='completed'",
                "state='intent'",
                "outstanding=1",
                "state='cancelled', work_delivery='completed'",
                "state='cancelled', work_delivery='uncertain', outstanding=1",
            ],
        )
        .await;
        store
            .begin_mcp_work(&owner, record.id, 4, 8, 2)
            .await
            .unwrap();
        store.cancel_mcp_work(&owner, record.id, 5).await.unwrap();
        let usage = McpOwnerUsage {
            calls_spent: 1,
            outstanding: 1,
        };
        assert_eq!(store.mcp_owner_usage(&owner).await.unwrap(), usage);
        reject_damage(
            &store,
            &owner,
            record.id,
            &[
                "settlement_digest=request_digest",
                "work_delivery='completed'",
                "call_charged=0",
                "outstanding=0",
            ],
        )
        .await;
    });
}
