//! Outbound creation intent and accepted identity are separate durable facts.
//! Existing intent never grants a second send, even after ownership/session change.
use super::*;
use crate::mcp::{McpAttemptContext, client::McpTaskState};

mod errors;
mod intent;
mod outcomes;
mod records;
pub use intent::McpRemoteTaskIntent;
use records::remote_record;
/// The durable epoch, compound server and caller's logical creation key.
#[derive(Clone, Copy, Debug)]
pub struct McpRemoteTaskAddress {
    /// Exact local session identity.
    pub session: Digest,
    /// Compound server digest.
    pub server: Digest,
    /// Logical key before owner and server namespacing.
    pub key: Digest,
}
impl McpRemoteTaskAddress {
    fn scoped(self, owner: &McpOwner, now_ms: i64, limits: &Limits) -> Result<Self, StoreError> {
        timestamp(now_ms)?;
        Ok(Self {
            key: remote_key(owner, self.server, self.key, limits)?,
            ..self
        })
    }
}
struct Remote<'a> {
    row_bytes: usize,
    tx: &'a Db,
    owner: &'a McpOwner,
    address: McpRemoteTaskAddress,
    now: i64,
    limits: &'a Limits,
}
impl Remote<'_> {
    fn record(&self) -> Result<McpRemoteTaskRecord, StoreError> {
        let McpRemoteTaskAddress {
            session,
            server,
            key,
        } = self.address;
        remote_record(self.tx, self.owner, session, server, key, self.limits)
    }
    fn log(&self, kind: &str) -> Result<(), StoreError> {
        remote_bytes(self.tx, self.owner, self.limits, self.row_bytes)?;
        Event {
            interaction: None,
            kind,
            now: self.now,
            payload: &Value::Text(self.address.key.to_string()),
        }
        .append(self.tx, self.owner, self.limits)
    }
}
/// Retained remote task attribution, independently bound to actual session authority.
#[derive(Clone)]
pub struct McpRemoteTaskRecord {
    /// Stable logical creation intent identity.
    pub key: Digest,
    /// Accepted task state, absent for an interrupted/unacknowledged creation.
    pub task: Option<McpTaskState>,
    /// Trusted originating attempt; never inferred from the latest pending RPC.
    pub origin: Option<McpOperationOrigin>,
    /// Conservative original operation protection.
    pub labels: SecurityLabels,
    /// Original operation deadline, never renewed by polling or progress.
    pub deadline_ms: i64,
    /// Local retention deadline fixed when acceptance was committed.
    pub expires_ms: Option<i64>,
    /// Exact original acceptance bytes, separate from the current status snapshot.
    pub acceptance: Option<Vec<u8>>,
    /// Exact final result/error bytes; bool distinguishes JSON-RPC error payloads.
    pub final_payload: Option<(bool, Vec<u8>)>,
    /// Terminal execution proven by a successful deferred tool result, distinct
    /// from the last receiver-supplied timestamped task observation.
    pub result_status: Option<crate::mcp::client::McpTaskStatus>,
    /// Exact error rejecting the original creating RPC, never a deferred result.
    pub create_error: Option<Vec<u8>>,
}
impl fmt::Debug for McpRemoteTaskRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpRemoteTaskRecord")
            .field("key", &self.key)
            .field("task", &self.task)
            .field("has_final", &self.final_payload.is_some())
            .finish_non_exhaustive()
    }
}
impl SqliteStore {
    async fn remote_write<T: Send + 'static>(
        &self,
        owner: &McpOwner,
        address: McpRemoteTaskAddress,
        now_ms: i64,
        apply: impl FnOnce(Remote<'_>) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let row_bytes = self.options.task_row_bytes;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                remote_session(&tx, &owner, address.session, address.server)?;
                let result = apply(Remote {
                    row_bytes,
                    tx: &tx,
                    owner: &owner,
                    address,
                    now,
                    limits: &limits,
                })?;
                tx.commit()?;
                Ok(result)
            })
            .await
            .map_err(StoreError::from_worker)
    }
    /// Reads protected creation evidence without dispatch or restoration. Historical
    /// evidence remains readable after transport closure; callers must authorize
    /// it just like interaction history. This grants no new epoch attribution.
    ///
    /// # Errors
    /// Returns a missing/cross-owner intent or corrupt stored identity.
    pub async fn inspect_mcp_remote_task_intent(
        &self,
        owner: &McpOwner,
        server: Digest,
        key: Digest,
    ) -> Result<McpRemoteTaskRecord, StoreError> {
        let key = remote_key(owner, server, key, &self.config.limits)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move|db|->Result<_,StoreError>{
            let session:String=db.query_row("SELECT session_id FROM mcp_remote_tasks WHERE intent_key=?1 AND owner_key=?2 AND server_digest=?3",params![key.to_string(),owner.key().to_string(),server.to_string()],|r|r.get(0)).optional()?.ok_or(StoreError::Missing)?;
            remote_record(db,&owner,session.parse().map_err(|_|StoreError::Corrupt)?,server,key,&limits)
        }).await.map_err(StoreError::from_worker)
    }
    /// Resolves explicit task metadata in this exact epoch. No last-active-operation
    /// guess is used. Session/owner generation, server, TTL and deadline are checked.
    ///
    /// # Errors
    /// Returns unknown/expired task, stale authority or corrupt attribution.
    pub async fn resolve_mcp_remote_task(
        &self,
        owner: &McpOwner,
        session: Digest,
        server: Digest,
        task_id: &str,
        now_ms: i64,
    ) -> Result<McpRemoteTaskRecord, StoreError> {
        timestamp(now_ms)?;
        self.check_text(task_id)?;
        let (owner, task_id, limits) = (
            owner.clone(),
            task_id.to_owned(),
            self.config.limits.clone(),
        );
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                remote_session(&tx, &owner, session, server)?;
                let record = resolve(&tx, &owner, session, server, &task_id, &limits)?;
                check_active(&record, now)?;
                tx.commit()?;
                Ok(record)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn resolve(
    tx: &Db,
    owner: &McpOwner,
    session: Digest,
    server: Digest,
    task_id: &str,
    limits: &Limits,
) -> Result<McpRemoteTaskRecord, StoreError> {
    let key:String=tx.query_row("SELECT intent_key FROM mcp_remote_tasks WHERE owner_key=?1 AND session_id=?2 AND server_digest=?3 AND task_id=?4",params![owner.key().to_string(),session.to_string(),server.to_string(),task_id],|r|r.get(0)).optional()?.ok_or(StoreError::Missing)?;
    let record = remote_record(
        tx,
        owner,
        session,
        server,
        key.parse().map_err(StoreError::corrupt)?,
        limits,
    )?;
    Ok(record)
}
fn check_active(record: &McpRemoteTaskRecord, now: i64) -> Result<(), StoreError> {
    if now >= record.deadline_ms || record.expires_ms.is_some_and(|e| now >= e) {
        return Err(StoreError::Expired);
    }
    if record.result_status.is_some()
        || record
            .task
            .as_ref()
            .is_some_and(|task| task.status().is_terminal())
    {
        return Err(StoreError::Terminal);
    }
    Ok(())
}
fn remote_session(
    db: &Db,
    owner: &McpOwner,
    session: Digest,
    server: Digest,
) -> Result<(), StoreError> {
    session_authority(db, owner, session, true)?;
    let actual: String = db.query_row(
        "SELECT server_digest FROM mcp_epochs WHERE session_id=?1",
        [session.to_string()],
        |r| r.get(0),
    )?;
    if actual != server.to_string() {
        return Err(StoreError::Fenced);
    }
    Ok(())
}
fn remote_key(
    owner: &McpOwner,
    server: Digest,
    key: Digest,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    identity(
        "remote-task-intent",
        vec![
            Value::Text(owner.key().to_string()),
            Value::Text(server.to_string()),
            Value::Text(key.to_string()),
        ],
        limits,
    )
}
fn remote_bytes(
    db: &Db,
    owner: &McpOwner,
    limits: &Limits,
    row_bytes: usize,
) -> Result<(), StoreError> {
    let (records,bytes):(usize,usize)=db.query_row("SELECT count(*),coalesce(sum(length(descriptor)+length(params)+coalesce(length(snapshot),0)+coalesce(length(acceptance),0)+coalesce(length(final_payload),0)+coalesce(length(create_error),0)),0) FROM mcp_remote_tasks WHERE owner_key=?1",[owner.key().to_string()],|r|Ok((r.get(0)?,r.get(1)?)))?;
    if records
        .checked_mul(row_bytes)
        .and_then(|n| n.checked_add(bytes))
        .is_none_or(|n| n > limits.max_document_bytes)
    {
        return Err(StoreError::Budget);
    }
    Ok(())
}

fn validate_execution_error(
    bytes: &[u8],
    task: &McpTaskState,
    limits: &Limits,
) -> Result<(), StoreError> {
    use crate::mcp::client::{McpRpcError, McpTaskStatus, mcp_related_task_id};
    let error = McpRpcError::from_bytes(bytes, limits).map_err(StoreError::invalid)?;
    if !matches!(
        task.status(),
        McpTaskStatus::Failed | McpTaskStatus::Cancelled
    ) || mcp_related_task_id(error.document().value()).map_err(StoreError::invalid)?
        != Some(task.task_id())
    {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
