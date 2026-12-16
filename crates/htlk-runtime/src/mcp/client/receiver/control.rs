//! Authorize each durable observation and recover cancellation receipts before mutating state.
use super::*;
use crate::mcp::client::interactions::Target;
type Reply = Result<Option<JsonDocument>, RuntimeFailure>;
struct Envelope<'a> {
    request: &'a JsonDocument,
    method: &'a str,
    fields: &'a Map,
}
struct Control<'a> {
    owner: &'a McpOwner,
    server: Digest,
    session: Digest,
    request: &'a JsonDocument,
    method: &'a str,
    task_id: &'a str,
}
impl McpTaskReceiver {
    /// Serves tasks/get/list/result/cancel as complete correlated JSON-RPC replies.
    /// Unknown methods return None. tasks/result polls durable state under a finite
    /// deadline and cancellation independent of the underlying task's lifetime.
    /// Cancellation is terminal in SQLite before a successful cancel reply exists.
    ///
    /// # Errors
    /// Returns malformed envelope, denied disclosure or storage/clock failure that
    /// prevents a safe protocol reply. Task parameter/state errors are JSON-RPC errors.
    pub async fn handle_request(
        &self,
        owner: &McpOwner,
        server: Digest,
        session: Digest,
        request: &JsonDocument,
        cancellation: Arc<McpCancellation>,
    ) -> Result<Option<JsonDocument>, RuntimeFailure> {
        let fields = as_map(request.value())?;
        let Some(Value::Text(method)) = fields.get("method") else {
            return Err(fail(FailureCode::McpProtocol));
        };
        if !matches!(
            method.as_str(),
            "tasks/get" | "tasks/list" | "tasks/result" | "tasks/cancel"
        ) {
            return Ok(None);
        }
        check_envelope(fields)?;
        self.dispatch_control(
            owner,
            server,
            session,
            Envelope {
                request,
                method,
                fields,
            },
            cancellation,
        )
        .await
    }
    async fn dispatch_control(
        &self,
        owner: &McpOwner,
        server: Digest,
        session: Digest,
        envelope: Envelope<'_>,
        cancellation: Arc<McpCancellation>,
    ) -> Reply {
        let Envelope {
            request,
            method,
            fields,
        } = envelope;
        let params = match fields.get("params") {
            None if method == "tasks/list" => None,
            Some(Value::Map(params)) => Some(params),
            _ => {
                return self
                    .error_reply(request, -32602, "Invalid task parameters.")
                    .map(Some);
            }
        };
        if method == "tasks/list" {
            return self
                .list(owner, server, session, request, params)
                .await
                .map(Some);
        }
        let Some(Value::Text(task_id)) = params.and_then(|params| params.get("taskId")) else {
            return self
                .error_reply(request, -32602, "Invalid task identity.")
                .map(Some);
        };
        let control = Control {
            owner,
            server,
            session,
            request,
            method,
            task_id,
        };
        if method == "tasks/cancel"
            && let Some(reply) = self.cancel_receipt(&control).await?
        {
            return Ok(Some(reply));
        }
        self.wait(&control, cancellation).await
    }
    async fn cancel_receipt(&self, control: &Control<'_>) -> Reply {
        let Control {
            owner,
            session,
            server,
            request,
            ..
        } = *control;
        match self
            .persistence
            .store
            .mcp_received_task_cancel_receipt(
                owner,
                session,
                server,
                request,
                self.persistence.clock.now_ms()?,
            )
            .await
        {
            Ok(Some(task)) => {
                let record = self.host.record(owner, task.interaction_id()).await?;
                self.host.authorize(
                    owner.host(),
                    owner,
                    Target {
                        server,
                        record: &record,
                    },
                    McpClientAction::Cancel,
                    None,
                )?;
                self.task_reply(request, &task)
            }
            Ok(None) => Ok(None),
            Err(error) => self.store_error_reply(request, error).map(Some),
        }
    }
    async fn wait(&self, control: &Control<'_>, cancellation: Arc<McpCancellation>) -> Reply {
        let request = control.request;
        let until = tokio::time::Instant::now()
            + Duration::from_millis(
                self.settings
                    .wait
                    .timeout_ms
                    .min(self.config.limits.timeout_ms),
            );
        loop {
            if let Some(reply) = self.observe(control).await? {
                return Ok(Some(reply));
            }
            if cancellation.is_cancelled() {
                return self
                    .error_reply(request, -32800, "Task result wait cancelled.")
                    .map(Some);
            }
            if tokio::time::Instant::now() >= until {
                return self
                    .error_reply(request, -32000, "Task result wait deadline exceeded.")
                    .map(Some);
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return self.error_reply(request, -32800, "Task result wait cancelled.").map(Some),
                _ = tokio::time::sleep_until((tokio::time::Instant::now() + Duration::from_millis(self.settings.wait.poll_ms)).min(until)) => {}
            }
        }
    }
    async fn observe(&self, control: &Control<'_>) -> Reply {
        let Control {
            owner,
            session,
            server,
            request,
            task_id,
            ..
        } = *control;
        let task = match self
            .persistence
            .store
            .mcp_received_task(
                owner,
                session,
                server,
                task_id,
                self.persistence.clock.now_ms()?,
            )
            .await
        {
            Ok(task) => task,
            Err(error) => return self.store_error_reply(request, error).map(Some),
        };
        self.authorized_result(control, task).await
    }
    async fn authorized_result(&self, control: &Control<'_>, task: McpReceivedTask) -> Reply {
        let Control {
            owner,
            server,
            request,
            method,
            ..
        } = *control;
        let record = self.host.record(owner, task.interaction_id()).await?;
        self.host.authorize(
            owner.host(),
            owner,
            Target {
                server,
                record: &record,
            },
            if method == "tasks/cancel" {
                McpClientAction::Cancel
            } else {
                McpClientAction::Inspect
            },
            None,
        )?;
        if method == "tasks/cancel" {
            return self.cancel(control).await;
        }
        if method == "tasks/get" {
            return self.task_reply(request, &task);
        }
        if let Some(result) = task.result() {
            self.host.authorize(
                owner.host(),
                owner,
                Target {
                    server,
                    record: &record,
                },
                McpClientAction::Deliver,
                Some(result.payload()),
            )?;
            let reply = if result.is_error() {
                self.reply(request, Err(McpRpcError::new(result.payload().clone())?))
            } else {
                self.result_reply(request, result.payload().clone())
            };
            return reply.map(Some);
        }
        Ok(None)
    }
    async fn cancel(&self, control: &Control<'_>) -> Reply {
        let Control {
            owner,
            session,
            server,
            request,
            ..
        } = *control;
        match self
            .persistence
            .store
            .cancel_mcp_received_task_request(
                owner,
                session,
                server,
                request,
                self.persistence.clock.now_ms()?,
            )
            .await
        {
            Ok(task) => self.task_reply(request, &task),
            Err(error) => self.store_error_reply(request, error).map(Some),
        }
    }
    fn task_reply(&self, request: &JsonDocument, task: &McpReceivedTask) -> Reply {
        self.result_reply(
            request,
            task.protocol_task(&self.representation)
                .map_err(RuntimeFailure::from_store)?,
        )
        .map(Some)
    }
}
fn check_envelope(fields: &Map) -> Result<(), RuntimeFailure> {
    let id = fields
        .get("id")
        .ok_or_else(FailureCode::McpProtocol.on_missing())?;
    McpRequestId::from_value(id)?;
    if fields.get("jsonrpc") != Some(&Value::Text("2.0".into()))
        || fields.get("result").is_some()
        || fields.get("error").is_some()
    {
        return Err(fail(FailureCode::McpProtocol));
    }
    Ok(())
}
