//! Resolve outstanding concurrency from retained evidence, never from transport status.
use super::*;
impl SqliteStore {
    pub(crate) async fn mcp_work_outcome(
        &self,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<(McpStoredInteraction, Option<McpLateReply>), StoreError> {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction()?;
                let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
                let evidence = record
                    .settlement_digest
                    .map(|digest| load(&tx, &record, digest, &limits, StoreError::Corrupt))
                    .transpose()?;
                tx.commit()?;
                Ok((record, evidence))
            })
            .await
            .map_err(StoreError::from_worker)
    }
    /// Explicitly reconciles uncertain work against a retained known-completion or
    /// known-not-started receipt. Cancellation, saved RPC replies, and spent calls
    /// remain immutable. The caller must authenticate and authorize reconciliation.
    ///
    /// # Errors
    /// Returns stale ownership, missing/conflicting evidence, wrong state or storage failure.
    pub async fn settle_mcp_work(
        &self,
        owner: &McpOwner,
        id: Digest,
        late_digest: Digest,
        now_ms: i64,
    ) -> Result<McpStoredInteraction, StoreError> {
        timestamp(now_ms)?;
        self.with_work(owner, id, now_ms, move |work| work.settle(late_digest))
            .await
    }
}
impl Work<'_, '_> {
    fn settle(self, late_digest: Digest) -> Result<McpStoredInteraction, StoreError> {
        let old = &self.old;
        if let Some(settlement) = old.settlement_digest {
            if settlement != late_digest {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(self.old);
        }
        if !matches!(old.state, McpWorkState::Cancelled | McpWorkState::Result) || !old.outstanding
        {
            return Err(StoreError::Invalid);
        }
        checked_usage(self.tx, self.owner)?;
        let evidence = load(self.tx, old, late_digest, self.limits, StoreError::Missing)?;
        self.release(late_digest, evidence)?;
        self.reload()
    }
    fn release(&self, late_digest: Digest, evidence: McpLateReply) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = *self;
        let id = old.id;
        let protection = protection(old, &evidence, limits)?;
        run::release(tx, owner, old, now, limits)?;
        tx.execute("UPDATE mcp_interactions SET outstanding=0,settlement_digest=?2,protection=?3,work_delivery=?4,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), late_digest.to_string(), protection, evidence.work_delivery.as_str()])?;
        if tx.execute(
            "UPDATE mcp_owners SET outstanding=outstanding-1 WHERE owner_key=?1 AND outstanding>0",
            [owner.key().to_string()],
        )? != 1
        {
            return Err(StoreError::Corrupt);
        }
        Event {
            interaction: Some(id),
            kind: "uncertain_work_settled",
            now,
            payload: &Value::Text(late_digest.to_string()),
        }
        .append(tx, owner, limits)?;
        Ok(())
    }
}
fn load(
    tx: &Db,
    old: &McpStoredInteraction,
    late_digest: Digest,
    limits: &Limits,
    missing: StoreError,
) -> Result<McpLateReply, StoreError> {
    let id = old.id;
    let mut statement = tx.prepare("SELECT digest,reply,protection,raw_digest,work_delivery,usage FROM mcp_late_results WHERE interaction_id=?1 AND digest=?2")?;
    let mut rows = statement.query(params![id.to_string(), late_digest.to_string()])?;
    let row = rows.next()?.ok_or(missing)?;
    let evidence = late_reply(row, id, &old.request, limits)?;
    drop(rows);
    statement.finish();
    Ok(evidence)
}
fn protection(
    old: &McpStoredInteraction,
    evidence: &McpLateReply,
    limits: &Limits,
) -> Result<Vec<u8>, StoreError> {
    if evidence.work_delivery == McpWorkDelivery::Uncertain {
        return Err(StoreError::Invalid);
    }
    let labels = old
        .labels
        .union(&evidence.labels, limits)
        .map_err(|_| StoreError::Invalid)?;
    let protection = cbor::encode(
        &labels.to_value(limits).map_err(|_| StoreError::Invalid)?,
        limits,
    )?;
    if protection.len() > limits.max_document_bytes / 8 {
        return Err(StoreError::Invalid);
    }
    Ok(protection)
}
