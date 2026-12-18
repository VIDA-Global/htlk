//! Creation rejection and retrieval errors are independent of deferred results.
use super::*;

impl SqliteStore {
    /// Retains a bounded protected tasks/result RPC error separately from the
    /// underlying operation's final payload. This never establishes completion.
    ///
    /// # Errors
    /// Returns stale authority, malformed error, missing acceptance or retention limits.
    pub async fn record_mcp_remote_task_retrieval_error(
        &self,
        owner: &McpOwner,
        address: McpRemoteTaskAddress,
        bytes: Vec<u8>,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let address = self.error_address(owner, address, now_ms, &bytes)?;
        self.remote_write(owner, address, now_ms, move |remote| {
            remote.retrieval_error(bytes)
        })
        .await
    }

    /// Retains a correlated creation error separately from acceptance and deferred
    /// results. The logical intent remains non-recreatable.
    ///
    /// # Errors
    /// Returns stale authority, invalid error, conflict or exhausted byte retention.
    pub async fn record_mcp_remote_task_create_error(
        &self,
        owner: &McpOwner,
        address: McpRemoteTaskAddress,
        bytes: Vec<u8>,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let address = self.error_address(owner, address, now_ms, &bytes)?;
        self.remote_write(owner, address, now_ms, move |remote| {
            remote.creation_error(bytes)
        })
        .await
    }

    fn error_address(
        &self,
        owner: &McpOwner,
        address: McpRemoteTaskAddress,
        now_ms: i64,
        bytes: &[u8],
    ) -> Result<McpRemoteTaskAddress, StoreError> {
        let limits = &self.config.limits;
        let address = address.scoped(owner, now_ms, limits)?;
        if bytes.len() > limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        crate::mcp::client::McpRpcError::from_bytes(bytes, limits).map_err(StoreError::invalid)?;
        Ok(address)
    }
}

impl Remote<'_> {
    fn retrieval_error(&self, bytes: Vec<u8>) -> Result<(), StoreError> {
        let Self {
            row_bytes: _,
            tx,
            owner,
            now,
            limits,
            address: McpRemoteTaskAddress { key, .. },
        } = *self;
        let old = self.record()?;
        if old.task.is_none() {
            return Err(StoreError::Missing);
        }
        let payload = Value::Array(vec![
            Value::Text(key.to_string()),
            Value::Text(hash_bytes(&bytes).to_string()),
            Value::Bytes(bytes),
        ]);
        let encoded = cbor::encode(&payload, limits)?;
        let existing: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND kind='remote_task_retrieval_error' AND payload=?2)", params![owner.key().to_string(), encoded], |row| row.get(0))?;
        if !existing {
            check_budget(tx, owner, encoded.len(), limits)?;
            Event {
                interaction: None,
                kind: "remote_task_retrieval_error",
                now,
                payload: &payload,
            }
            .append(tx, owner, limits)?;
        }
        Ok(())
    }

    fn creation_error(&self, bytes: Vec<u8>) -> Result<(), StoreError> {
        let key = self.address.key;
        let tx = self.tx;
        let old = self.record()?;
        if old.task.is_some() || old.create_error.is_some_and(|old| old != bytes) {
            return Err(StoreError::IdempotencyConflict);
        }
        tx.execute("UPDATE mcp_remote_tasks SET create_error=?2,create_error_digest=?3 WHERE intent_key=?1",params![key.to_string(),bytes,hash_bytes(&bytes).to_string()])?;
        self.log("remote_task_create_error")
    }
}

fn check_budget(tx: &Db, owner: &McpOwner, size: usize, limits: &Limits) -> Result<(), StoreError> {
    let (count, retained): (usize, usize) = tx.query_row("SELECT count(*),coalesce(sum(length(payload)),0) FROM mcp_events WHERE owner_key=?1 AND kind='remote_task_retrieval_error'", [owner.key().to_string()], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if count >= 64 || retained.saturating_add(size) > limits.max_document_bytes {
        return Err(StoreError::Budget);
    }
    Ok(())
}
