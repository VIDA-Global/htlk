//! Mutating work commands recheck ownership and load the exact interaction under one lock.
use super::*;
mod claims;
mod delivery;
mod settlement;

struct Work<'a, 'db> {
    tx: &'a rusqlite::Transaction<'db>,
    owner: &'a McpOwner,
    now: i64,
    limits: &'a Limits,
    old: McpStoredInteraction,
}

impl SqliteStore {
    async fn with_work<T: Send + 'static>(
        &self,
        owner: &McpOwner,
        id: Digest,
        now_ms: i64,
        apply: impl FnOnce(Work<'_, '_>) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
                let result = apply(Work {
                    tx: &tx,
                    owner: &owner,
                    now,
                    limits: &limits,
                    old,
                })?;
                tx.commit()?;
                Ok(result)
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Atomically reserves a host call and concurrency before first dispatch.
    /// Existing intents/results never grant another dispatch, even after restart.
    ///
    /// # Errors
    /// Returns stale authority, expired interaction, exhausted budget or store failure.
    pub async fn begin_mcp_work(
        &self,
        owner: &McpOwner,
        id: Digest,
        now_ms: i64,
        maximum_calls: u64,
        maximum_concurrency: u64,
    ) -> Result<McpWorkClaim, StoreError> {
        timestamp(now_ms)?;
        self.with_work(owner, id, now_ms, move |work| {
            work.begin(maximum_calls, maximum_concurrency)
        })
        .await
    }
}

impl Work<'_, '_> {
    fn reload(&self) -> Result<McpStoredInteraction, StoreError> {
        interaction(self.tx, self.owner, self.old.id, self.limits)?.ok_or(StoreError::Missing)
    }

    fn begin(
        self,
        maximum_calls: u64,
        maximum_concurrency: u64,
    ) -> Result<McpWorkClaim, StoreError> {
        if self.old.state != McpWorkState::Pending {
            return Ok(McpWorkClaim::Existing(self.old));
        }
        session_authority(self.tx, self.owner, self.old.session, true)?;
        self.check_deadline()?;
        let totals = checked_usage(self.tx, self.owner)?;
        if totals.calls_spent >= maximum_calls || totals.outstanding >= maximum_concurrency {
            return Err(StoreError::Budget);
        }
        run::reserve(self.tx, self.owner, &self.old, self.now, self.limits)?;
        self.charge(totals)?;
        self.reload().map(McpWorkClaim::Started)
    }

    fn check_deadline(&self) -> Result<(), StoreError> {
        if self.now >= self.old.deadline_ms {
            return Err(StoreError::Deadline(FailureCode::Timeout));
        }
        Ok(())
    }

    fn charge(&self, totals: McpOwnerUsage) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = *self;
        let id = old.id;
        let (calls, outstanding) = (totals.calls_spent as i64, totals.outstanding as i64);
        let calls = calls.checked_add(1).ok_or(StoreError::Invalid)?;
        let outstanding = outstanding.checked_add(1).ok_or(StoreError::Invalid)?;
        tx.execute(
            "UPDATE mcp_owners SET calls_spent=?2,outstanding=?3 WHERE owner_key=?1",
            params![owner.key().to_string(), calls, outstanding],
        )?;
        tx.execute("UPDATE mcp_interactions SET state='intent',work_delivery='uncertain',outstanding=1,call_charged=1,revision=revision+1 WHERE interaction_id=?1", [id.to_string()])?;
        Event {
            interaction: Some(id),
            kind: "work_intent",
            now,
            payload: &Value::Integer(calls),
        }
        .append(tx, owner, limits)?;
        Ok(())
    }
}
