//! Separate correlated task completion from errors retrieving the result.
use super::*;
use crate::mcp::client::{McpClientPersistence, McpRpcError};
use crate::store::McpRemoteTaskAddress;

impl McpRemoteTask {
    /// Retrieves the underlying tool result, including while input_required so
    /// related callbacks can make progress. This RPC is independently bounded;
    /// cancelling its wait is not remote task cancellation.
    /// An error is an underlying execution result only with a previously observed
    /// failed/cancelled status and matching task metadata. Otherwise `Retrieval`
    /// preserves uncertainty; the host may explicitly inspect/poll the known task.
    pub async fn result(
        &mut self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskReply<()>, McpTaskError> {
        let limits = self.operation_limits(limits)?;
        let reply = rpc(
            &self.session,
            "tasks/result",
            self.params()?,
            limits,
            cancellation,
            &self.response_limits,
        )
        .await?;
        let value = self.record_result(&reply).await;
        Ok(McpTaskReply { reply, value })
    }

    async fn record_result(&mut self, reply: &McpClientReply) -> Result<Option<()>, McpTaskError> {
        let value = match &reply.result {
            Ok(Ok(document)) => self.accept_result(document).map(Some),
            Ok(Err(error)) => self.accept_error(error),
            Err(_) => Ok(None),
        };
        if value == Err(McpTaskError::Retrieval)
            && let (Some(key), Some(persistence), Ok(Err(error))) =
                (self.intent_key, self.session.persistence(), &reply.result)
        {
            self.retain_error(persistence, key, error).await?;
        }
        if matches!(value, Ok(Some(()))) {
            self.persist(None, Some(reply)).await?;
        }
        value
    }

    fn accept_result(&mut self, document: &JsonDocument) -> Result<(), McpTaskError> {
        crate::validate_mcp_tool_result(document, self.session.representation_limits())
            .map_err(|_| McpTaskError::InvalidResponse)?;
        if mcp_related_task_id(document.value())? != Some(self.state.id.as_str()) {
            return Err(McpTaskError::InvalidResponse);
        }
        let is_error = matches!(
            map(document.value())?.get("isError"),
            Some(Value::Bool(true))
        );
        self.accept_status(document.digest(), is_error)
    }

    fn accept_status(&mut self, digest: Digest, is_error: bool) -> Result<(), McpTaskError> {
        if (self.state.status == McpTaskStatus::Completed && is_error)
            || (self.state.status == McpTaskStatus::Failed && !is_error)
        {
            return Err(McpTaskError::InvalidTransition);
        }
        if self
            .result_identity
            .is_some_and(|identity| identity != digest)
        {
            return Err(McpTaskError::InvalidTransition);
        }
        self.result_identity = Some(digest);
        self.result_status = Some(if self.state.status == McpTaskStatus::Cancelled {
            McpTaskStatus::Cancelled
        } else if is_error {
            McpTaskStatus::Failed
        } else {
            McpTaskStatus::Completed
        });
        Ok(())
    }

    fn accept_error(&mut self, error: &McpRpcError) -> Result<Option<()>, McpTaskError> {
        if matches!(
            self.state.status,
            McpTaskStatus::Failed | McpTaskStatus::Cancelled
        ) && mcp_related_task_id(error.document().value()).ok().flatten()
            == Some(self.state.id.as_str())
        {
            if self
                .result_identity
                .is_some_and(|identity| identity != error.document().digest())
            {
                Err(McpTaskError::InvalidTransition)
            } else {
                self.result_identity = Some(error.document().digest());
                self.result_status = Some(self.state.status);
                Ok(Some(()))
            }
        } else {
            Err(McpTaskError::Retrieval)
        }
    }

    async fn retain_error(
        &self,
        persistence: &McpClientPersistence,
        key: Digest,
        error: &McpRpcError,
    ) -> Result<(), McpTaskError> {
        persistence
            .store
            .record_mcp_remote_task_retrieval_error(
                self.session.owner(),
                McpRemoteTaskAddress {
                    session: self
                        .session
                        .durable_identity()
                        .ok_or(McpTaskError::InvalidInput)?,
                    server: self
                        .session
                        .server()
                        .digest(self.session.representation_limits())
                        .map_err(|_| McpTaskError::InvalidInput)?,
                    key,
                },
                error.as_bytes().to_vec(),
                persistence
                    .clock
                    .now_ms()
                    .map_err(|e| McpTaskError::Persistence(e.code()))?,
            )
            .await
            .map_err(|e| McpTaskError::Persistence(e.code()))
    }
}
