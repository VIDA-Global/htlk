//! Pin acceptance once and keep observed state separate from the final wire payload.
use super::*;

impl SqliteStore {
    /// Saves acceptance before any poll/result request. Repeated acceptance must
    /// preserve both identity and exact acceptance bytes. Lifetime is not reset.
    ///
    /// # Errors
    /// Returns stale/unknown intent, conflicting identity, malformed state or bounds.
    pub async fn accept_mcp_remote_task(
        &self,
        owner: &McpOwner,
        address: McpRemoteTaskAddress,
        task: McpTaskState,
        acceptance: Vec<u8>,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let address = address.scoped(owner, now_ms, &self.config.limits)?;
        if acceptance.len() > self.config.limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        self.remote_write(owner, address, now_ms, move |remote| {
            remote.accept(task, acceptance)
        })
        .await
    }

    /// Saves an independently admitted successor or immutable final result/error.
    /// Original result/error bytes are separate from acceptance and status state.
    ///
    /// # Errors
    /// Returns terminal regression, conflicting final bytes, expiry or stale authority.
    pub async fn update_mcp_remote_task(
        &self,
        owner: &McpOwner,
        address: McpRemoteTaskAddress,
        task: Option<McpTaskState>,
        final_payload: Option<(bool, Vec<u8>)>,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let address = address.scoped(owner, now_ms, &self.config.limits)?;
        self.remote_write(owner, address, now_ms, move |remote| {
            remote.update(task, final_payload)
        })
        .await
    }
}

impl Remote<'_> {
    fn accept(&self, task: McpTaskState, acceptance: Vec<u8>) -> Result<(), StoreError> {
        if repeated(self.record()?, &task, &acceptance)? {
            return Ok(());
        }
        let Self { tx, now, limits, .. } = *self;
        let key = self.address.key;
        validate_acceptance(&task, &acceptance, limits)?;
        let expires = task
            .remaining_ttl_ms(now)
            .map(|ttl| now.checked_add(ttl as i64).ok_or(StoreError::Invalid))
            .transpose()?;
        tx.execute("UPDATE mcp_remote_tasks SET task_id=?2,snapshot=?3,acceptance=?4,expires_ms=?5,snapshot_digest=?6,acceptance_digest=?7 WHERE intent_key=?1",params![key.to_string(),task.task_id(),task.document().as_bytes(),acceptance,expires,hash_bytes(task.document().as_bytes()).to_string(),hash_bytes(&acceptance).to_string()])?;
        self.log("remote_task_accepted")
    }

    fn update(
        &self,
        task: Option<McpTaskState>,
        final_payload: Option<(bool, Vec<u8>)>,
    ) -> Result<(), StoreError> {
        let now = self.now;
        let old = self.record()?;
        if old.expires_ms.is_some_and(|e| now >= e) {
            return Err(StoreError::Expired);
        }
        let previous = old.task.ok_or(StoreError::Missing)?;
        if let Some(task) = &task {
            let tx = self.tx;
            let key = self.address.key;
            previous
                .validate_successor(task)
                .map_err(|_| StoreError::Terminal)?;
            if old
                .result_status
                .is_some_and(|status| status != task.status())
            {
                return Err(StoreError::Terminal);
            }
            tx.execute(
                "UPDATE mcp_remote_tasks SET snapshot=?2,snapshot_digest=?3 WHERE intent_key=?1",
                params![
                    key.to_string(),
                    task.document().as_bytes(),
                    hash_bytes(task.document().as_bytes()).to_string()
                ],
            )?;
        }
        if let Some((error, bytes)) = final_payload {
            self.save_payload(&previous, task.as_ref(), error, bytes)?;
        }
        self.log("remote_task_observed")
    }

    fn save_payload(
        &self,
        previous: &McpTaskState,
        successor: Option<&McpTaskState>,
        error: bool,
        bytes: Vec<u8>,
    ) -> Result<(), StoreError> {
        let limits = self.limits;
        if bytes.len() > limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        let document = JsonDocument::new(&bytes, limits).map_err(StoreError::invalid)?;
        // An RPC error needs an already observed terminal state. A tool
        // result must agree with the snapshot this transaction will publish.
        if error {
            validate_execution_error(&bytes, previous, limits)?;
        } else {
            self.result(successor.unwrap_or(previous), &document)?;
        }
        persist(self.tx, self.address.key, error, bytes)
    }

    fn result(&self, previous: &McpTaskState, document: &JsonDocument) -> Result<(), StoreError> {
        let tx = self.tx;
        let key = self.address.key;
        let limits = self.limits;
        crate::validate_mcp_tool_result(document, limits).map_err(StoreError::invalid)?;
        if crate::mcp::client::mcp_related_task_id(document.value()).map_err(StoreError::invalid)?
            != Some(previous.task_id())
        {
            return Err(StoreError::Invalid);
        }
        let failed = map(document.value())?.get("isError") == Some(&Value::Bool(true));
        let status = status(previous, failed)?;
        tx.execute(
            "UPDATE mcp_remote_tasks SET result_status=?2 WHERE intent_key=?1",
            params![key.to_string(), status],
        )?;
        Ok(())
    }
}

fn status(previous: &McpTaskState, failed: bool) -> Result<&'static str, StoreError> {
    let status = if previous.status() == crate::mcp::client::McpTaskStatus::Cancelled {
        "cancelled"
    } else if failed {
        "failed"
    } else {
        "completed"
    };
    if (previous.status() == crate::mcp::client::McpTaskStatus::Completed && failed)
        || (previous.status() == crate::mcp::client::McpTaskStatus::Failed && !failed)
    {
        return Err(StoreError::Terminal);
    }
    Ok(status)
}

fn persist(tx: &Db, key: Digest, error: bool, bytes: Vec<u8>) -> Result<(), StoreError> {
    let previous:Option<(String,Vec<u8>)>=tx.query_row("SELECT final_kind,final_payload FROM mcp_remote_tasks WHERE intent_key=?1 AND final_kind IS NOT NULL",[key.to_string()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let kind = if error {
        "error"
    } else {
        "result"
    };
    if previous.is_some_and(|p| p != (kind.into(), bytes.clone())) {
        return Err(StoreError::IdempotencyConflict);
    }
    tx.execute("UPDATE mcp_remote_tasks SET final_kind=?2,final_payload=?3,final_digest=?4 WHERE intent_key=?1",params![key.to_string(),kind,bytes,hash_bytes(&bytes).to_string()])?;
    Ok(())
}

fn repeated(
    old: McpRemoteTaskRecord,
    task: &McpTaskState,
    acceptance: &[u8],
) -> Result<bool, StoreError> {
    if old.create_error.is_some() {
        return Err(StoreError::IdempotencyConflict);
    }
    if let Some(previous) = old.task {
        if previous.task_id() != task.task_id() || old.acceptance.as_deref() != Some(acceptance) {
            return Err(StoreError::IdempotencyConflict);
        }
        return Ok(true);
    }
    Ok(false)
}

fn validate_acceptance(
    task: &McpTaskState,
    acceptance: &[u8],
    limits: &Limits,
) -> Result<(), StoreError> {
    check_creation(task, &creation_document(acceptance, limits)?)
}

pub(super) fn creation_document(
    acceptance: &[u8],
    limits: &Limits,
) -> Result<JsonDocument, StoreError> {
    let parsed = JsonDocument::new(acceptance, limits).map_err(StoreError::invalid)?;
    htlk_analyzer::validate_mcp_message(
        htlk_analyzer::McpMessageKind::CreateTaskResult,
        &parsed,
        limits,
    )
    .map_err(StoreError::invalid)?;
    Ok(parsed)
}

pub(super) fn check_creation(task: &McpTaskState, parsed: &JsonDocument) -> Result<(), StoreError> {
    if task.status() != crate::mcp::client::McpTaskStatus::Working {
        return Err(StoreError::Invalid);
    }
    let fields = map(parsed.value())?;
    if fields.get("content").is_some() || fields.get("isError").is_some() {
        return Err(StoreError::Invalid);
    }
    if let Some(related) =
        crate::mcp::client::mcp_related_task_id(parsed.value()).map_err(StoreError::invalid)?
        && related != task.task_id()
    {
        return Err(StoreError::Invalid);
    }
    if fields.get("task") != Some(task.document().value()) {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
