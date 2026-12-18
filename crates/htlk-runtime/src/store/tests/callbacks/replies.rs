use super::*;
mod late;
use crate::mcp::client::McpWorkDelivery::{self, Completed, Uncertain};

const ERROR: &[u8] = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"service"}}"#;
const OK: &[u8] = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#;

#[actix::test]
async fn owner_call_and_concurrency_limits_diverge_only_after_explicit_completion() {
    let r = Run::new(|_| {}).await;
    let first = r.sample().await.unwrap().id;
    let second =
        r.db.receive_run_mcp_interaction(
            &r.owner,
            Some(r.origin.clone()),
            r.request(2, "sampling/createMessage"),
        )
        .await
        .unwrap();
    let begin = |id, calls, active| r.db.begin_mcp_work(&r.owner, id, 5, calls, active);
    begin(first, 1, 1).await.unwrap();
    r.db.cancel_mcp_work(&r.owner, first, 6).await.unwrap();
    for (calls, active) in [(1, 2), (2, 1)] {
        assert!(matches!(
            begin(second.id, calls, active).await,
            Err(StoreError::Budget)
        ));
        let pending = r.db.mcp_interaction(&r.owner, second.id).await.unwrap();
        assert_eq!(pending.revision, second.revision);
        assert!(!pending.call_charged && !pending.outstanding);
        r.check_charges(2).await;
    }
    let evidence = McpLateEvidence {
        reply: OK.to_vec(),
        labels: Default::default(),
        work_delivery: Completed,
        usage: None,
    };
    let digest =
        r.db.retain_mcp_late_reply(&r.owner, first, evidence, 1)
            .await
            .unwrap();
    r.db.settle_mcp_work(&r.owner, first, digest, 7)
        .await
        .unwrap();
    assert!(matches!(
        begin(second.id, 1, 1).await,
        Err(StoreError::Budget)
    ));
    r.check_charges(1).await;
    assert!(matches!(
        begin(second.id, 2, 1).await,
        Ok(McpWorkClaim::Started(_))
    ));
}

#[actix::test]
async fn pending_work_can_record_a_rejection_but_not_a_cancellation_or_success() {
    let mut r = Run::new(|_| {}).await;
    let pending = r.sample().await.unwrap();
    let id = pending.id;
    r.db.config.limits.max_document_bytes = 8192;
    let save = |bytes| r.db.record_mcp_cancelled_reply(&r.owner, id, bytes, 6);
    assert_eq!(
        save(ERROR.to_vec()).await.unwrap_err(),
        StoreError::Terminal
    );
    assert_eq!(save(vec![0; 1025]).await.unwrap_err(), StoreError::Invalid);
    assert_eq!(
        r.reply(id, "key", OK, Completed, None).await.unwrap_err(),
        StoreError::Terminal
    );
    let saved = r
        .reply(id, "key", ERROR, McpWorkDelivery::NotStarted, None)
        .await
        .unwrap();
    assert_eq!(saved.revision, pending.revision + 1);
    assert!(!saved.call_charged && !saved.outstanding);
    assert_eq!(saved.reply.as_deref(), Some(ERROR));
}

#[actix::test]
async fn reconciliation_requires_terminal_uncertainty_and_the_recorded_delivery() {
    let r = Run::new(|_| {}).await;
    let id = r.started().await;
    let settle = |digest| r.db.settle_mcp_work(&r.owner, id, digest, 8);
    assert_eq!(
        settle(hash_bytes(OK)).await.unwrap_err(),
        StoreError::Invalid
    );
    r.db.cancel_mcp_work(&r.owner, id, 7).await.unwrap();
    let evidence = McpLateEvidence {
        reply: OK.to_vec(),
        labels: Default::default(),
        work_delivery: Completed,
        usage: None,
    };
    let digest =
        r.db.retain_mcp_late_reply(&r.owner, id, evidence, 1)
            .await
            .unwrap();
    let closed = settle(digest).await.unwrap();
    assert_eq!(closed.work_delivery, Completed);
    r.alter("UPDATE mcp_interactions SET work_delivery='not_started'")
        .await;
    assert!(matches!(
        r.db.mcp_work_outcome(&r.owner, id).await,
        Err(StoreError::Corrupt)
    ));
    r.alter("UPDATE mcp_interactions SET work_delivery='completed'")
        .await;
    assert_eq!(settle(digest).await.unwrap().revision, closed.revision);
    r.check_charges(1).await;

    let r = Run::new(|_| {}).await;
    let id = r.started().await;
    r.reply(id, "known", OK, Completed, None).await.unwrap();
    assert_eq!(
        r.db.settle_mcp_work(&r.owner, id, digest, 8)
            .await
            .unwrap_err(),
        StoreError::Invalid
    );
    r.check_charges(1).await;
}

#[actix::test]
async fn matching_digests_cannot_override_current_request_and_reply_byte_limits() {
    for request_size in [1024, 1025] {
        let mut r = Run::new(|_| {}).await;
        let mut request = r.request(1, "sampling/createMessage");
        request.request.resize(request_size, b' ');
        let saved =
            r.db.receive_run_mcp_interaction(&r.owner, Some(r.origin.clone()), request)
                .await
                .unwrap();
        r.db.begin_mcp_work(&r.owner, saved.id, 5, 8, 8)
            .await
            .unwrap();
        let mut reply = OK.to_vec();
        reply.resize(2049 - request_size, b' ');
        r.reply(saved.id, "known", &reply, Completed, None)
            .await
            .unwrap();
        r.db.config.limits.max_document_bytes = 8192;
        assert_eq!(
            r.db.mcp_interaction(&r.owner, saved.id).await.unwrap_err(),
            StoreError::Corrupt
        );
        r.db.config.limits.max_document_bytes = 8200;
        let verified = r.db.mcp_interaction(&r.owner, saved.id).await.unwrap();
        assert_eq!(verified.reply, Some(reply));
        assert_eq!(verified.request, saved.request);
    }
}

impl Run {
    async fn started(&self) -> Digest {
        let id = self.sample().await.unwrap().id;
        self.db
            .begin_mcp_work(&self.owner, id, 5, 8, 8)
            .await
            .unwrap();
        id
    }

    async fn reply(
        &self,
        id: Digest,
        key: &str,
        bytes: &[u8],
        delivery: McpWorkDelivery,
        usage: Option<Value>,
    ) -> Result<McpStoredInteraction, StoreError> {
        let submission = McpReplySubmission {
            responder: self.owner.host(),
            idempotency_key: key,
            reply: bytes.to_vec(),
            labels: Default::default(),
            now_ms: 7,
        };
        self.db
            .complete_mcp_work(&self.owner, id, submission, usage, delivery)
            .await
    }
}

#[actix::test]
async fn service_receipts_bind_original_bytes_and_delivery_even_across_new_keys() {
    let r = Run::new(|_| {}).await;
    let id = r.started().await;
    let saved = r.reply(id, "one", ERROR, Uncertain, None).await.unwrap();
    assert!(saved.outstanding);
    for key in ["one", "two"] {
        for (raw, delivery) in [(ERROR, Completed), (OK, Completed)] {
            assert_eq!(
                r.reply(id, key, raw, delivery, None).await.unwrap_err(),
                StoreError::IdempotencyConflict
            );
        }
        let replay = r.reply(id, key, ERROR, Uncertain, None).await.unwrap();
        assert_eq!(replay.revision, saved.revision);
        assert_eq!(replay.reply.as_deref(), Some(ERROR));
    }
    r.check_charges(2).await;
}

#[actix::test]
async fn cancelling_and_acknowledging_a_reply_cannot_release_uncertain_work() {
    let r = Run::new(|_| {}).await;
    let id = r.started().await;
    let send = |accepted| r.db.record_mcp_delivery(&r.owner, id, accepted, 7);
    assert_eq!(send(false).await, Err(StoreError::Invalid));
    r.db.cancel_mcp_work(&r.owner, id, 7).await.unwrap();
    let save = |bytes| r.db.record_mcp_cancelled_reply(&r.owner, id, bytes, 7);
    assert_eq!(save(OK.to_vec()).await.unwrap_err(), StoreError::Invalid);
    let saved = save(ERROR.to_vec()).await.unwrap();
    assert_eq!(save(ERROR.to_vec()).await.unwrap().revision, saved.revision);
    assert_eq!(
        save([ERROR, b" "].concat()).await.unwrap_err(),
        StoreError::IdempotencyConflict
    );
    assert_eq!(send(true).await, Err(StoreError::Invalid));
    send(false).await.unwrap();
    send(true).await.unwrap();
    send(true).await.unwrap();
    let record = r.db.mcp_interaction(&r.owner, id).await.unwrap();
    assert_eq!(record.send_attempts, 1);
    assert_eq!(record.revision, saved.revision + 2);
    assert!(record.transport_accepted && record.outstanding);
    let evidence = McpLateEvidence {
        reply: OK.to_vec(),
        labels: Default::default(),
        work_delivery: Completed,
        usage: None,
    };
    let digest =
        r.db.retain_mcp_late_reply(&r.owner, id, evidence, 1)
            .await
            .unwrap();
    let settle = |hash| r.db.settle_mcp_work(&r.owner, id, hash, 8);
    let closed = settle(digest).await.unwrap();
    assert_eq!(settle(digest).await.unwrap().revision, closed.revision);
    assert_eq!(
        settle(hash_bytes(OK)).await.unwrap_err(),
        StoreError::IdempotencyConflict
    );
    assert_eq!(closed.reply.as_deref(), Some(ERROR));
    assert!(!closed.outstanding);
    r.check_charges(1).await;
}

#[actix::test]
async fn oversized_proposals_do_not_consume_a_receipt_or_publish_partial_usage() {
    let mut r = Run::new(|_| {}).await;
    let id = r.started().await;
    r.db.config.limits.max_document_bytes = 8192;
    let oversized = vec![0; 1025];
    for (key, reply, usage) in [
        ("", OK, None),
        ("key", oversized.as_slice(), None),
        ("key", OK, Some(Value::Bytes(oversized.clone()))),
        ("key", br#"{"id":1,"result":{}}"#, None),
    ] {
        assert_eq!(
            r.reply(id, key, reply, Completed, usage).await.unwrap_err(),
            StoreError::Invalid
        );
    }
    let usage = Value::Bytes(vec![7; 1021]);
    let saved = r
        .reply(id, "key", OK, Completed, Some(usage.clone()))
        .await
        .unwrap();
    assert_eq!(saved.usage, Some(usage));
    assert_eq!(saved.reply.as_deref(), Some(OK));
}
