//! Reserve full result capacity before issuing a receiver-selected identity.
use super::*;
impl SqliteStore {
    /// Atomically assigns a random receiver ID to an already-admitted interaction.
    /// This must precede begin_mcp_work and sending CreateTaskResult. Redelivery of
    /// the same interaction returns the same identity without another reservation.
    ///
    /// # Errors
    /// Returns malformed/unsupported augmentation, expired authority or quota failure.
    pub async fn create_mcp_received_task(
        &self,
        owner: &McpOwner,
        source: McpReceiverSession,
        id: Digest,
        now_ms: i64,
        budget: McpReceivedTaskLimits,
    ) -> Result<McpReceivedTask, StoreError> {
        timestamp(now_ms)?;
        // Every legal ledger reply must fit after association metadata is added.
        // Reserving that capacity now avoids losing a final result to late quota
        // exhaustion. The original ledger already limits replies to one eighth.
        if budget.result_bytes < self.config.limits.max_document_bytes / 8 + 256
            || budget.result_bytes > self.config.limits.max_document_bytes / 4
            || self.config.limits.max_depth < 4
        {
            return Err(StoreError::Invalid);
        }
        self.receiver_write(owner, source, now_ms, move |receiver| {
            receiver.create(id, budget)
        })
        .await
    }
}
impl Receiver<'_> {
    fn create(
        &self,
        id: Digest,
        budget: McpReceivedTaskLimits,
    ) -> Result<McpReceivedTask, StoreError> {
        let work = self.work(id)?;
        let (method, requested) = augmentation(&work, budget, self.limits)?;
        if let Some(task) = self.existing(id)? {
            return Ok(task);
        }
        if work.state != McpWorkState::Pending || self.now >= work.deadline_ms {
            return Err(StoreError::Terminal);
        }
        self.capacity(budget)?;
        self.insert(id, budget, &method, requested)
    }
    fn work(&self, id: Digest) -> Result<McpStoredInteraction, StoreError> {
        let work =
            interaction(self.tx, &self.owner, id, self.limits)?.ok_or(StoreError::Missing)?;
        if work.session != self.source.session || work.generation != self.owner.generation() {
            return Err(StoreError::Fenced);
        }
        Ok(work)
    }
    fn existing(&self, id: Digest) -> Result<Option<McpReceivedTask>, StoreError> {
        let Self {
            tx, ref owner, now, ..
        } = *self;
        let existing: Option<String> = tx
            .query_row(
                "SELECT task_id FROM mcp_received_tasks WHERE owner_key=?1 AND interaction_id=?2",
                params![owner.key().to_string(), id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            let task = self.load(&existing)?;
            if now >= task.expires_ms {
                return Err(StoreError::Expired);
            }
            return Ok(Some(task));
        }
        Ok(None)
    }
    fn capacity(&self, budget: McpReceivedTaskLimits) -> Result<(), StoreError> {
        let Self {
            tx, ref owner, now, ..
        } = *self;
        checked_usage(tx, owner)?;
        let (records, reserved): (usize, usize) = tx.query_row("SELECT count(*),coalesce(sum(result_capacity),0) FROM mcp_received_tasks WHERE owner_key=?1", [owner.key().to_string()], |r| Ok((r.get(0)?,r.get(1)?)))?;
        let metadata = records
            .checked_add(1)
            .and_then(|n| self.row_bytes.checked_mul(n));
        if records >= budget.records
            || reserved
                .checked_add(budget.result_bytes)
                .and_then(|n| metadata.and_then(|bytes| n.checked_add(bytes)))
                .is_none_or(|n| n > budget.retained_bytes)
        {
            return Err(StoreError::Budget);
        }
        // Expired retention cannot release possibly dispatched work capacity.
        let active: usize = tx.query_row("SELECT count(*) FROM mcp_received_tasks t JOIN mcp_interactions i ON i.interaction_id=t.interaction_id WHERE t.owner_key=?1 AND (i.outstanding=1 OR (i.state IN ('pending','intent') AND i.deadline_ms>?2))", params![owner.key().to_string(),now], |r| r.get(0))?;
        if active >= budget.active {
            return Err(StoreError::Budget);
        }
        Ok(())
    }
    fn insert(
        &self,
        id: Digest,
        budget: McpReceivedTaskLimits,
        method: &str,
        requested: u64,
    ) -> Result<McpReceivedTask, StoreError> {
        let Self {
            row_bytes: _,
            tx,
            ref owner,
            source: McpReceiverSession { session, server },
            now,
            limits,
        } = *self;
        let ttl = requested.min(budget.maximum_ttl_ms);
        let expires = now
            .checked_add(ttl as i64)
            .filter(|n| *n <= MAX_PROTOCOL_TIME)
            .ok_or(StoreError::Invalid)?;
        // SQLite obtains fresh PRNG entropy; IDs are never requestor-selected.
        // Authorization is always owner/server bound, not bearer-ID secrecy.
        let task_id: String =
            tx.query_row("SELECT lower(hex(randomblob(32)))", [], |r| r.get(0))?;
        tx.execute("INSERT INTO mcp_received_tasks(task_id,owner_key,server_digest,session_id,interaction_id,generation,method,created_ms,updated_ms,expires_ms,ttl_ms,poll_interval_ms,status,revision,result_capacity) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?9,?10,?11,'working',1,?12)", params![task_id,owner.key().to_string(),server.to_string(),session.to_string(),id.to_string(),owner.generation(),method,now,expires,ttl as i64,budget.poll_interval_ms as i64,budget.result_bytes as i64])?;
        Event {
            interaction: Some(id),
            kind: "receiver_task_accepted",
            now,
            payload: &Value::Text(task_id.clone()),
        }
        .append(tx, owner, limits)?;
        self.load(&task_id)
    }
}
fn augmentation(
    work: &McpStoredInteraction,
    budget: McpReceivedTaskLimits,
    limits: &Limits,
) -> Result<(String, u64), StoreError> {
    let request = JsonDocument::new(&work.request, limits).map_err(StoreError::corrupt)?;
    let fields = map(request.value())?;
    let Value::Text(method) = field(fields, "method")? else {
        return Err(StoreError::Invalid);
    };
    if !matches!(
        method.as_str(),
        "sampling/createMessage" | "elicitation/create"
    ) {
        return Err(StoreError::Invalid);
    }
    let requested = ttl(fields, budget)?;
    Ok((method.clone(), requested))
}
fn ttl(fields: &Map, budget: McpReceivedTaskLimits) -> Result<u64, StoreError> {
    let params = map(field(fields, "params")?)?;
    let metadata = map(field(params, "task")?)?;
    let requested = match metadata.get("ttl") {
        None => budget.default_ttl_ms,
        Some(Value::Integer(n)) if *n >= 0 => *n as u64,
        _ => return Err(StoreError::Invalid),
    };
    Ok(requested)
}
