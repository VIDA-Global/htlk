//! Cancellation and transport receipts cannot settle uncertain operations.
use super::*;

impl SqliteStore {
    /// Records cancellation without releasing possibly dispatched work reservations.
    /// A saved result remains immutable. No protocol response is sent by storage.
    ///
    /// # Errors
    /// Returns stale authority, missing interaction or storage failure.
    pub async fn cancel_mcp_work(
        &self,
        owner: &McpOwner,
        id: Digest,
        now_ms: i64,
    ) -> Result<McpStoredInteraction, StoreError> {
        timestamp(now_ms)?;
        self.with_work(owner, id, now_ms, move |work| work.cancel())
            .await
    }

    /// Saves a protocol error for an already cancelled interaction without changing
    /// underlying work delivery, charges, or reservations. Deadlines do not prevent
    /// recording this terminal refusal; the owner and session must still be live.
    ///
    /// # Errors
    /// Returns stale authority, wrong state, conflicting reply or malformed error.
    pub async fn record_mcp_cancelled_reply(
        &self,
        owner: &McpOwner,
        id: Digest,
        reply: Vec<u8>,
        now_ms: i64,
    ) -> Result<McpStoredInteraction, StoreError> {
        timestamp(now_ms)?;
        if reply.len() > self.config.limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        self.with_work(owner, id, now_ms, move |work| work.cancelled_reply(reply))
            .await
    }

    /// Records attempted send or transport acceptance of an existing immutable
    /// reply. This does not authorize rerunning its handler or original operation.
    ///
    /// # Errors
    /// Returns stale authority/session, missing result, or storage failure.
    pub async fn record_mcp_delivery(
        &self,
        owner: &McpOwner,
        id: Digest,
        accepted: bool,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        self.with_work(owner, id, now_ms, move |work| work.delivery(accepted))
            .await
    }
}

impl Work<'_, '_> {
    fn cancel(self) -> Result<McpStoredInteraction, StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = self;
        let id = old.id;
        if matches!(old.state, McpWorkState::Result | McpWorkState::Cancelled) {
            return Ok(self.old);
        }
        tx.execute("UPDATE mcp_interactions SET state='cancelled',revision=revision+1 WHERE interaction_id=?1", [id.to_string()])?;
        Event {
            interaction: Some(id),
            kind: "work_cancelled",
            now,
            payload: &Value::Bool(old.outstanding),
        }
        .append(tx, owner, limits)?;
        self.reload()
    }

    fn cancelled_reply(self, reply: Vec<u8>) -> Result<McpStoredInteraction, StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = self;
        let id = old.id;
        self.check_cancelled(&reply)?;
        let digest = hash_bytes(&reply);
        if let Some(previous) = old.reply_digest {
            if previous != digest {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(self.old);
        }
        tx.execute("UPDATE mcp_interactions SET reply=?2,reply_digest=?3,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), reply, digest.to_string()])?;
        Event {
            interaction: Some(id),
            kind: "cancelled_reply_recorded",
            now,
            payload: &Value::Text(digest.to_string()),
        }
        .append(tx, owner, limits)?;
        self.reload()
    }

    fn check_cancelled(&self, reply: &[u8]) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            ref old,
            limits,
            ..
        } = *self;
        if old.state != McpWorkState::Cancelled {
            return Err(StoreError::Terminal);
        }
        session_authority(tx, owner, old.session, true)?;
        validate_reply(&old.request, reply, limits)?;
        validate_work_reply(reply, McpWorkDelivery::Uncertain, limits)?;
        Ok(())
    }

    fn delivery(&self, accepted: bool) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = *self;
        let id = old.id;
        session_authority(tx, owner, old.session, true)?;
        let Some(attempts) = attempts(old, accepted)? else {
            return Ok(());
        };
        tx.execute("UPDATE mcp_interactions SET send_attempts=?2,transport_accepted=?3,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), attempts as i64, accepted || old.transport_accepted])?;
        Event {
            interaction: Some(id),
            kind: if accepted {
                "reply_transport_accepted"
            } else {
                "reply_send_attempted"
            },
            now,
            payload: &Value::Integer(attempts as i64),
        }
        .append(tx, owner, limits)?;
        Ok(())
    }
}

fn attempts(old: &McpStoredInteraction, accepted: bool) -> Result<Option<u64>, StoreError> {
    if old.reply.is_none() || (accepted && old.send_attempts == 0) {
        return Err(StoreError::Invalid);
    }
    if accepted && old.transport_accepted {
        return Ok(None);
    }
    let attempts = old
        .send_attempts
        .checked_add(u64::from(!accepted))
        .filter(|v| *v <= i64::MAX as u64)
        .ok_or(StoreError::Invalid)?;
    Ok(Some(attempts))
}
