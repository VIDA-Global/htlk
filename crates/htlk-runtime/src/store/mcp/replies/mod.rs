//! Check wire correlation and commit responder receipts before dispatch.
use super::*;
mod late;
pub use late::McpLateEvidence;
pub(super) use late::late_reply;

/// A complete callback reply with the identity of the responder and retry key.
pub struct McpReplySubmission<'a> {
    /// Authenticated responder.
    pub responder: &'a HostContext,
    /// Stable key scoped to the owner and responder.
    pub idempotency_key: &'a str,
    /// Original JSON-RPC response bytes.
    pub reply: Vec<u8>,
    /// Additional response protections.
    pub labels: SecurityLabels,
    /// Observed time for authority and deadline checks.
    pub now_ms: i64,
}
enum Completion {
    Human,
    Service {
        usage: Option<Value>,
        delivery: McpWorkDelivery,
    },
}
struct Reply {
    id: Digest,
    responder: HostContext,
    idempotency_key: String,
    reply: Vec<u8>,
    labels: SecurityLabels,
    usage: Option<Vec<u8>>,
    work_delivery: McpWorkDelivery,
    live_reply: bool,
    digest: Digest,
}
impl SqliteStore {
    /// Records an immutable complete wire reply before sending, with a durable
    /// responder receipt. An equal receipt/result returns the saved facts. This
    /// method cannot revive cancelled, expired or stale-generation work.
    ///
    /// # Errors
    /// Returns stale authority, invalid/corrupt result, receipt conflict or expiry.
    pub async fn complete_mcp_work(
        &self,
        owner: &McpOwner,
        id: Digest,
        submission: McpReplySubmission<'_>,
        usage: Option<Value>,
        work_delivery: McpWorkDelivery,
    ) -> Result<McpStoredInteraction, StoreError> {
        self.commit_reply(
            owner,
            id,
            submission,
            Completion::Service {
                usage,
                delivery: work_delivery,
            },
        )
        .await
    }
    /// Accepts a human reply only while the original session remains live. Exact
    /// historical receipts remain retrievable without authorizing a new delivery.
    ///
    /// # Errors
    /// Returns stale session/ownership, expiry, conflicting key or malformed reply.
    pub async fn submit_mcp_reply(
        &self,
        owner: &McpOwner,
        id: Digest,
        submission: McpReplySubmission<'_>,
    ) -> Result<McpStoredInteraction, StoreError> {
        self.commit_reply(owner, id, submission, Completion::Human)
            .await
    }
    async fn commit_reply(
        &self,
        owner: &McpOwner,
        id: Digest,
        submission: McpReplySubmission<'_>,
        completion: Completion,
    ) -> Result<McpStoredInteraction, StoreError> {
        let now_ms = submission.now_ms;
        let reply = self.prepare_mcp_reply(id, submission, completion)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                let record = reply.commit(&tx, &owner, now, &limits)?;
                tx.commit()?;
                Ok(record)
            })
            .await
            .map_err(StoreError::from_worker)
    }
    fn prepare_mcp_reply(
        &self,
        id: Digest,
        submission: McpReplySubmission<'_>,
        completion: Completion,
    ) -> Result<Reply, StoreError> {
        let McpReplySubmission {
            responder,
            idempotency_key,
            reply,
            labels,
            now_ms,
        } = submission;
        timestamp(now_ms)?;
        self.check_text(responder.principal())?;
        self.check_text(idempotency_key)?;
        if idempotency_key.is_empty() || reply.len() > self.config.limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        let (usage, work_delivery, live_reply) = match completion {
            Completion::Human => (None, McpWorkDelivery::Completed, true),
            Completion::Service { usage, delivery } => (usage, delivery, false),
        };
        let usage = encode_usage(usage, &self.config.limits)?;
        Ok(Reply {
            id,
            responder: responder.clone(),
            idempotency_key: idempotency_key.into(),
            digest: hash_bytes(&reply),
            reply,
            labels,
            usage,
            work_delivery,
            live_reply,
        })
    }
}
fn encode_usage(usage: Option<Value>, limits: &Limits) -> Result<Option<Vec<u8>>, StoreError> {
    let usage = usage
        .map(|value| cbor::encode(&value, limits))
        .transpose()?;
    if usage
        .as_ref()
        .is_some_and(|value| value.len() > limits.max_document_bytes / 8)
    {
        return Err(StoreError::Invalid);
    }
    Ok(usage)
}
impl Reply {
    fn commit(
        &self,
        tx: &rusqlite::Transaction<'_>,
        owner: &McpOwner,
        now: i64,
        limits: &Limits,
    ) -> Result<McpStoredInteraction, StoreError> {
        let old = self.checked_interaction(tx, owner, limits)?;
        if self.replayed(tx, owner, &old)? {
            return Ok(old);
        }
        if old.state == McpWorkState::Result {
            self.confirm(tx, owner, &old, now, limits)?;
            return Ok(old);
        }
        self.check_live(tx, owner, &old, now)?;
        self.record(tx, owner, &old, now, limits)?;
        interaction(tx, owner, self.id, limits)?.ok_or(StoreError::Missing)
    }
    fn checked_interaction(
        &self,
        tx: &Db,
        owner: &McpOwner,
        limits: &Limits,
    ) -> Result<McpStoredInteraction, StoreError> {
        let old = interaction(tx, owner, self.id, limits)?.ok_or(StoreError::Missing)?;
        validate_reply(&old.request, &self.reply, limits)?;
        validate_work_reply(&self.reply, self.work_delivery, limits)?;
        checked_usage(tx, owner)?;
        Ok(old)
    }
    fn replayed(
        &self,
        tx: &Db,
        owner: &McpOwner,
        old: &McpStoredInteraction,
    ) -> Result<bool, StoreError> {
        let Self {
            id,
            digest,
            work_delivery,
            responder,
            idempotency_key,
            ..
        } = self;
        let receipt: Option<(String, String, String)> = tx.query_row("SELECT interaction_id,reply_digest,work_delivery FROM mcp_receipts WHERE owner_key=?1 AND principal=?2 AND idempotency_key=?3",
                params![owner.key().to_string(), responder.principal(), idempotency_key], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        if let Some(receipt) = receipt {
            if receipt
                != (
                    id.to_string(),
                    digest.to_string(),
                    work_delivery.as_str().into(),
                )
            {
                return Err(StoreError::IdempotencyConflict);
            }
            if old.reply_digest != Some(*digest) {
                return Err(StoreError::Corrupt);
            }
            return Ok(true);
        }
        Ok(false)
    }
    fn confirm(
        &self,
        tx: &Db,
        owner: &McpOwner,
        old: &McpStoredInteraction,
        now: i64,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Self {
            id,
            digest,
            work_delivery,
            ..
        } = *self;
        let initial: String = tx.query_row("SELECT work_delivery FROM mcp_receipts WHERE owner_key=?1 AND interaction_id=?2 LIMIT 1", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?.ok_or(StoreError::Corrupt)?;
        if old.reply_digest != Some(digest) || initial != work_delivery.as_str() {
            return Err(StoreError::IdempotencyConflict);
        }
        self.receipt(tx, owner)?;
        Event {
            interaction: Some(id),
            kind: "reply_receipt",
            now,
            payload: &Value::Text(digest.to_string()),
        }
        .append(tx, owner, limits)
    }
    fn receipt(&self, tx: &Db, owner: &McpOwner) -> Result<(), StoreError> {
        let Self {
            id,
            digest,
            work_delivery,
            responder,
            idempotency_key,
            ..
        } = self;
        tx.execute(
            "INSERT INTO mcp_receipts VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                owner.key().to_string(),
                responder.principal(),
                idempotency_key,
                id.to_string(),
                digest.to_string(),
                work_delivery.as_str()
            ],
        )?;
        Ok(())
    }
    fn check_live(
        &self,
        tx: &Db,
        owner: &McpOwner,
        old: &McpStoredInteraction,
        now: i64,
    ) -> Result<(), StoreError> {
        let Self {
            work_delivery,
            live_reply,
            ..
        } = *self;
        if live_reply {
            session_authority(tx, owner, old.session, true)?;
        }
        if old.state != McpWorkState::Intent
            && !(old.state == McpWorkState::Pending && work_delivery == McpWorkDelivery::NotStarted)
        {
            return Err(StoreError::Terminal);
        }
        if old.generation != owner.generation() {
            return Err(StoreError::Fenced);
        }
        if now >= old.deadline_ms {
            return Err(StoreError::Deadline(FailureCode::Timeout));
        }
        Ok(())
    }
    fn record(
        &self,
        tx: &rusqlite::Transaction<'_>,
        owner: &McpOwner,
        old: &McpStoredInteraction,
        now: i64,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Self {
            id,
            digest,
            work_delivery,
            ref reply,
            ref usage,
            ..
        } = *self;
        let protection = encode_protection(
            &old.labels
                .union(&self.labels, limits)
                .map_err(|_| StoreError::Invalid)?,
            limits,
        )?;
        let outstanding = work_delivery == McpWorkDelivery::Uncertain;
        tx.execute("UPDATE mcp_interactions SET state='result',outstanding=?6,work_delivery=?7,reply=?2,reply_digest=?3,protection=?4,usage=?5,revision=revision+1 WHERE interaction_id=?1",
                params![id.to_string(), reply, digest.to_string(), protection, usage, outstanding, work_delivery.as_str()])?;
        if old.outstanding && !outstanding {
            run::release(tx, owner, old, now, limits)?;
            if tx.execute("UPDATE mcp_owners SET outstanding=outstanding-1 WHERE owner_key=?1 AND outstanding>0", [owner.key().to_string()])? != 1 { return Err(StoreError::Corrupt); }
        }
        self.receipt(tx, owner)?;
        Event {
            interaction: Some(id),
            kind: "reply_recorded",
            now,
            payload: &Value::Array(vec![
                Value::Text(digest.to_string()),
                Value::Text(work_delivery.as_str().into()),
            ]),
        }
        .append(tx, owner, limits)
    }
}
fn encode_protection(protection: &SecurityLabels, limits: &Limits) -> Result<Vec<u8>, StoreError> {
    let protection = cbor::encode(
        &protection
            .to_value(limits)
            .map_err(|_| StoreError::Invalid)?,
        limits,
    )?;
    if protection.len() > limits.max_document_bytes / 8 {
        return Err(StoreError::Invalid);
    }
    Ok(protection)
}
pub(in crate::store::mcp) fn validate_reply(
    request: &[u8],
    reply: &[u8],
    limits: &Limits,
) -> Result<(), StoreError> {
    let request = JsonDocument::new(request, limits).map_err(|_| StoreError::Corrupt)?;
    let reply = JsonDocument::new(reply, limits).map_err(|_| StoreError::Invalid)?;
    let fields = map(reply.value())?;
    if fields.get("jsonrpc") != Some(&Value::Text("2.0".into()))
        || fields.get("id") != map(request.value())?.get("id")
        || fields.get("method").is_some()
    {
        return Err(StoreError::Invalid);
    }
    validate_payload(fields)
}
fn validate_payload(fields: &cbor::Map) -> Result<(), StoreError> {
    match (fields.get("result"), fields.get("error")) {
        (Some(Value::Map(_)), None) => Ok(()),
        (None, Some(Value::Map(error)))
            if matches!(error.get("code"), Some(Value::Integer(_)))
                && matches!(error.get("message"), Some(Value::Text(_))) =>
        {
            Ok(())
        }
        _ => Err(StoreError::Invalid),
    }
}
pub(in crate::store::mcp) fn validate_work_reply(
    reply: &[u8],
    delivery: McpWorkDelivery,
    limits: &Limits,
) -> Result<(), StoreError> {
    let reply = JsonDocument::new(reply, limits).map_err(|_| StoreError::Invalid)?;
    if delivery != McpWorkDelivery::Completed && map(reply.value())?.get("result").is_some() {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
