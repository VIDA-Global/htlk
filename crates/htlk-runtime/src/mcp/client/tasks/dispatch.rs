//! Claim the logical operation once before dispatch. Acceptance is not a final result.
use super::*;
#[cfg(test)]
mod tests;
use crate::mcp::client::McpClientPersistence;
use crate::store::{McpRemoteTaskAddress, McpRemoteTaskIntent};

impl McpPreparedToolCall {
    /// Executes exactly one request. In particular, PossiblySent after a lost
    /// create acknowledgement is returned unchanged and never reissued.
    pub async fn dispatch(
        self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskReply<McpToolTaskAcceptance>, McpTaskError> {
        self.dispatch_inner(limits, cancellation, None, None).await
    }

    pub(crate) async fn dispatch_operation(
        self,
        request: McpRequest,
        context: Option<crate::mcp::McpAttemptContext>,
    ) -> Result<McpTaskReply<McpToolTaskAcceptance>, McpTaskError> {
        let limits = McpTaskLimits::new(
            request.max_response_bytes,
            request.timeout_ms,
            self.session.client_options().graph_task_requests,
            self.session.client_options().graph_task_items,
            self.session.client_limits().retained_bytes,
            self.session.client_options().graph_task_poll_ms,
        )?;
        let cancellation = request.cancellation.clone();
        self.dispatch_inner(limits, cancellation, Some(request), context)
            .await
    }

    async fn dispatch_inner(
        self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
        request: Option<McpRequest>,
        context: Option<crate::mcp::McpAttemptContext>,
    ) -> Result<McpTaskReply<McpToolTaskAcceptance>, McpTaskError> {
        let response_limits = request
            .as_ref()
            .map(|r| r.response_limits.clone())
            .unwrap_or_else(|| self.session.representation_limits().clone());
        if matches!(self.mode, McpToolTaskMode::Task { .. })
            && let Some(persistence) = self.session.persistence()
        {
            self.claim(persistence, context.as_ref(), limits).await?;
        }
        let mut request = request.unwrap_or_else(|| McpRequest {
            response_limits: self.session.representation_limits().clone(),
            cancellation,
            cancellation_grace_ms: self
                .session
                .client_limits()
                .cancellation_grace_ms
                .min(limits.timeout_ms),
            method: "tools/call".into(),
            params: self.params.value().clone(),
            timeout_ms: limits
                .timeout_ms
                .min(self.session.client_limits().timeout_ms),
            max_response_bytes: limits
                .response_bytes
                .min(self.session.client_limits().frame_bytes),
            idempotency_key: None,
        });
        request.params = self.params.value().clone();
        let task_key = if matches!(self.mode, McpToolTaskMode::Task { .. })
            && self.session.persistence().is_some()
        {
            Some(self.logical_key)
        } else {
            None
        };
        let reply = self
            .session
            .invoke_task_context(request, context, task_key)
            .await;
        let mut value = success(&reply).map(|doc| self.interpret(doc)).transpose();
        if let Ok(Some(McpToolTaskAcceptance::Accepted(task))) = &mut value {
            task.response_limits = response_limits;
            if let Some(persistence) = self.session.persistence() {
                match self.register(persistence, &reply, task).await {
                    Ok(()) => task.intent_key = Some(self.logical_key),
                    Err(error) => value = Err(error),
                }
            }
        }
        Ok(McpTaskReply { reply, value })
    }

    async fn claim(
        &self,
        persistence: &McpClientPersistence,
        context: Option<&crate::mcp::McpAttemptContext>,
        limits: McpTaskLimits,
    ) -> Result<(), McpTaskError> {
        let now = persistence
            .clock
            .now_ms()
            .map_err(|e| McpTaskError::Persistence(e.code()))?;
        let deadline = context
            .as_ref()
            .map_or(now.saturating_add(limits.timeout_ms as i64), |c| {
                c.deadline_ms
            });
        let claimed = persistence
            .store
            .claim_mcp_remote_task(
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
                    key: self.logical_key,
                },
                McpRemoteTaskIntent {
                    descriptor: self.descriptor.clone(),
                    params: self.params.clone(),
                    context: context.cloned(),
                    deadline_ms: deadline,
                    maximum: self.session.client_limits().requests_per_session,
                },
                now,
            )
            .await
            .map_err(|e| McpTaskError::Persistence(e.code()))?;
        if !claimed {
            return Err(McpTaskError::Persistence(
                crate::failure::FailureCode::EffectUncertain,
            ));
        }
        Ok(())
    }

    fn interpret(&self, document: &JsonDocument) -> Result<McpToolTaskAcceptance, McpTaskError> {
        match self.mode {
            McpToolTaskMode::Inline => {
                crate::validate_mcp_tool_result(document, self.session.representation_limits())
                    .map_err(|_| McpTaskError::InvalidResponse)?;
                Ok(McpToolTaskAcceptance::Inline)
            },
            McpToolTaskMode::Task { .. } => {
                let state = self.creation(document)?;
                if state.status != McpTaskStatus::Working {
                    return Err(McpTaskError::InvalidTransition);
                }
                // Acceptance metadata may be omitted by peers; if supplied it
                // must never bind the acceptance to a different task.
                if let Some(id) = mcp_related_task_id(document.value())?
                    && id != state.id
                {
                    return Err(McpTaskError::InvalidResponse);
                }
                Ok(McpToolTaskAcceptance::Accepted(Box::new(
                    McpRemoteTask::new(self.session.clone(), state)?,
                )))
            },
        }
    }

    fn creation(&self, document: &JsonDocument) -> Result<McpTaskState, McpTaskError> {
        validate_mcp_message(
            McpMessageKind::CreateTaskResult,
            document,
            self.session.representation_limits(),
        )
        .map_err(|_| McpTaskError::InvalidResponse)?;
        let fields = map(document.value())?;
        if fields.get("content").is_some() || fields.get("isError").is_some() {
            return Err(McpTaskError::InvalidResponse);
        }
        let state = state(
            fields.get("task").ok_or(McpTaskError::InvalidResponse)?,
            self.session.representation_limits(),
        )?;
        Ok(state)
    }

    async fn register(
        &self,
        persistence: &McpClientPersistence,
        reply: &McpClientReply,
        task: &McpRemoteTask,
    ) -> Result<(), McpTaskError> {
        if let Some(registered) = &reply.task_registration {
            return registered
                .as_ref()
                .map(|_| ())
                .map_err(|e| McpTaskError::Persistence(e.code()));
        }
        persistence
            .store
            .accept_mcp_remote_task(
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
                    key: self.logical_key,
                },
                task.state.clone(),
                reply.raw_result.clone().unwrap_or_else(|| {
                    success(reply)
                        .expect("admitted acceptance")
                        .as_bytes()
                        .to_vec()
                }),
                persistence
                    .clock
                    .now_ms()
                    .map_err(|e| McpTaskError::Persistence(e.code()))?,
            )
            .await
            .map_err(|e| McpTaskError::Persistence(e.code()))
    }
}
