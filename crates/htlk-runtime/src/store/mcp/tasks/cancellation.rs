//! A correlated cancellation receipt and terminal task commit together.
use super::*;

#[derive(Clone, Copy)]
struct Receipt {
    key: Digest,
    digest: Digest,
}

impl SqliteStore {
    /// Commits terminal task cancellation and cancels the wrapped interaction in
    /// one transaction before any protocol response. Call charges, reservations
    /// and underlying uncertain delivery remain unchanged. A concurrent saved
    /// completion wins if it commits first; otherwise it can only be late evidence.
    ///
    /// # Errors
    /// Returns Terminal for completed/failed/cancelled tasks; never revives them.
    pub async fn cancel_mcp_received_task(
        &self,
        owner: &McpOwner,
        session: Digest,
        server: Digest,
        task_id: &str,
        now_ms: i64,
    ) -> Result<McpReceivedTask, StoreError> {
        self.cancel_received_task_inner(
            owner,
            McpReceiverSession { session, server },
            task_id,
            now_ms,
            None,
        )
        .await
    }

    /// Cancels an exact task RPC with a receipt committed atomically with terminal
    /// cancellation. Identical redelivery returns the saved cancellation state;
    /// a different request ID against that terminal task still returns Terminal.
    ///
    /// # Errors
    /// Returns invalid parameters, changed request payload, terminal or stale task.
    pub async fn cancel_mcp_received_task_request(
        &self,
        owner: &McpOwner,
        session: Digest,
        server: Digest,
        request: &JsonDocument,
        now_ms: i64,
    ) -> Result<McpReceivedTask, StoreError> {
        let (task_id, key, digest) = cancel_request(request, session, &self.config.limits)?;
        self.cancel_received_task_inner(
            owner,
            McpReceiverSession { session, server },
            &task_id,
            now_ms,
            Some(Receipt { key, digest }),
        )
        .await
    }

    /// Looks up a recorded cancellation RPC before authorization/disclosure. No
    /// mutation or fresh cancellation occurs. Saved receipts survive task expiry,
    /// while ownership/session fences still apply; this is replay, not revival.
    ///
    /// # Errors
    /// Returns changed payload under the same RPC ID, stale authority or corruption.
    pub async fn mcp_received_task_cancel_receipt(
        &self,
        owner: &McpOwner,
        session: Digest,
        server: Digest,
        request: &JsonDocument,
        now_ms: i64,
    ) -> Result<Option<McpReceivedTask>, StoreError> {
        timestamp(now_ms)?;
        let (task_id, key, digest) = cancel_request(request, session, &self.config.limits)?;
        self.receiver_write(
            owner,
            McpReceiverSession { session, server },
            now_ms,
            move |r| r.receipt(&task_id, Receipt { key, digest }),
        )
        .await
    }

    async fn cancel_received_task_inner(
        &self,
        owner: &McpOwner,
        source: McpReceiverSession,
        task_id: &str,
        now_ms: i64,
        receipt: Option<Receipt>,
    ) -> Result<McpReceivedTask, StoreError> {
        timestamp(now_ms)?;
        self.check_text(task_id)?;
        let task_id = task_id.to_owned();
        self.receiver_write(owner, source, now_ms, move |r| r.cancel(&task_id, receipt))
            .await
    }
}

impl Receiver<'_> {
    fn cancel(
        &self,
        task_id: &str,
        receipt: Option<Receipt>,
    ) -> Result<McpReceivedTask, StoreError> {
        if let Some(receipt) = receipt
            && let Some(saved) = self.receipt(task_id, receipt)?
        {
            return Ok(saved);
        }
        let task = self.current(task_id)?;
        self.stop(&task)?;
        if let Some(receipt) = receipt {
            self.save_receipt(&task, receipt)?;
        }
        self.load(task_id)
    }

    fn stop(&self, task: &McpReceivedTask) -> Result<(), StoreError> {
        let Self {
            tx,
            ref owner,
            now,
            limits,
            ..
        } = *self;
        if task.status.is_terminal() {
            return Err(StoreError::Terminal);
        }
        cancel_interaction(tx, owner, task.interaction_id, now, limits)?;
        let payload = task_error(&task.task_id, -32800, "Task cancelled.", limits)?;
        finish_task(
            tx,
            owner,
            task,
            Completion {
                status: McpReceivedTaskStatus::Cancelled,
                error: true,
                payload,
                source: None,
            },
            now,
            limits,
        )
    }

    fn save_receipt(&self, task: &McpReceivedTask, receipt: Receipt) -> Result<(), StoreError> {
        let Self {
            row_bytes: _,
            tx,
            ref owner,
            source: McpReceiverSession { session, .. },
            now,
            limits,
        } = *self;
        let Receipt { key, digest } = receipt;
        let task_id = &task.task_id;
        tx.execute("INSERT INTO mcp_received_task_cancel_receipts(request_key,session_id,task_id,request_digest) VALUES(?1,?2,?3,?4)", params![key.to_string(),session.to_string(),task_id,digest.to_string()])?;
        Event {
            interaction: Some(task.interaction_id),
            kind: "receiver_task_cancel_receipt",
            now,
            payload: &Value::Text(key.to_string()),
        }
        .append(tx, owner, limits)?;
        Ok(())
    }

    fn receipt(
        &self,
        task_id: &str,
        receipt: Receipt,
    ) -> Result<Option<McpReceivedTask>, StoreError> {
        let Self {
            tx: db,
            ref owner,
            source: McpReceiverSession { server, .. },
            limits,
            ..
        } = *self;
        let Receipt { key, digest } = receipt;
        let saved: Option<(String,String)> = db.query_row("SELECT task_id,request_digest FROM mcp_received_task_cancel_receipts WHERE request_key=?1",[key.to_string()],|r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((saved_id, saved_digest)) = saved else {
            return Ok(None);
        };
        if saved_id != task_id || saved_digest != digest.to_string() {
            return Err(StoreError::IdempotencyConflict);
        }
        let task = load_task(db, owner, server, task_id, limits)?.ok_or(StoreError::Missing)?;
        if task.status != McpReceivedTaskStatus::Cancelled {
            return Err(StoreError::Corrupt);
        }
        Ok(Some(task))
    }
}

fn cancel_request(
    request: &JsonDocument,
    session: Digest,
    limits: &Limits,
) -> Result<(String, Digest, Digest), StoreError> {
    let fields = map(request.value())?;
    check_envelope(fields)?;
    let id = McpRequestId::from_value(field(fields, "id")?).map_err(StoreError::invalid)?;
    let Value::Text(task_id) = field(map(field(fields, "params")?)?, "taskId")? else {
        return Err(StoreError::Invalid);
    };
    let key = identity(
        "receiver-task-cancel",
        vec![Value::Text(session.to_string()), id.to_value()],
        limits,
    )?;
    Ok((task_id.clone(), key, request.digest()))
}

fn check_envelope(fields: &Map) -> Result<(), StoreError> {
    if fields.get("jsonrpc") != Some(&Value::Text("2.0".into()))
        || fields.get("method") != Some(&Value::Text("tasks/cancel".into()))
        || fields.get("result").is_some()
        || fields.get("error").is_some()
    {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
