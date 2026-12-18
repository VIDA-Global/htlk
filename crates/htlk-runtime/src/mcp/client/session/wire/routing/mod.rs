//! Admit each envelope once, then route requests, notifications and replies independently.
use super::*;
mod events;
mod registration;
mod replies;

impl Wire {
    pub(super) async fn route(
        self: &Arc<Self>,
        bytes: &[u8],
        associated: Option<&McpRequestId>,
        allow_response: bool,
    ) -> Result<(), RuntimeFailure> {
        let document = self.frame(bytes)?;
        let fields = as_map(document.value())?;
        let Some(method) = fields.get("method") else {
            return self
                .response(fields, bytes, associated, allow_response)
                .await;
        };
        let method = as_text(method)?;
        if fields.get("result").is_some() || fields.get("error").is_some() {
            return Err(fail(FailureCode::McpProtocol));
        }
        if let Some(id) = fields.get("id") {
            let id = McpRequestId::from_value(id)?;
            self.incoming_request(document, id, bytes, associated).await
        } else {
            self.incoming_event(method, &document, fields, associated, bytes.len())
                .await
        }
    }

    fn frame(&self, bytes: &[u8]) -> Result<JsonDocument, RuntimeFailure> {
        let received = self.received.fetch_add(1, Ordering::Relaxed);
        if received >= self.config.limits.messages_per_session as u64
            || (self.initialization.get().is_none()
                && received >= self.config.options.initialization_messages as u64)
        {
            return Err(fail(FailureCode::McpProtocol));
        }
        let document =
            JsonDocument::new(bytes, &self.limits).map_err(FailureCode::McpProtocol.redact())?;
        let fields = as_map(document.value())?;
        if fields.get("jsonrpc") != Some(&Value::Text("2.0".into())) {
            return Err(fail(FailureCode::McpProtocol));
        }
        Ok(document)
    }

    async fn incoming_request(
        self: &Arc<Self>,
        document: JsonDocument,
        id: McpRequestId,
        bytes: &[u8],
        associated: Option<&McpRequestId>,
    ) -> Result<(), RuntimeFailure> {
        let fields = as_map(document.value())?;
        let method = as_text(get(fields, "method")?)?;
        if self.initialization.get().is_some() {
            if self.config.task_receiver.is_some()
                && matches!(
                    method,
                    "tasks/get" | "tasks/list" | "tasks/result" | "tasks/cancel"
                )
            {
                return self.start_task_control(document);
            }
            if self.callback_supported(method) {
                let related = self.related(fields).await?;
                return self
                    .start_callback(document, bytes.to_vec(), id, associated.cloned(), related)
                    .inspect_err(|_| self.end(McpSessionEnd::CallbackFailure));
            }
        }
        self.default_response(method, fields, id).await
    }

    async fn related(
        &self,
        fields: &Map,
    ) -> Result<Option<crate::store::McpRemoteTaskRecord>, RuntimeFailure> {
        let Some(params) = fields.get("params") else {
            return Ok(None);
        };
        let Some(task_id) =
            mcp_related_task_id(params).map_err(FailureCode::McpProtocol.redact())?
        else {
            return Ok(None);
        };
        let persistence = self
            .config
            .persistence
            .as_ref()
            .ok_or_else(FailureCode::McpProtocol.on_missing())?;
        Ok(Some(
            persistence
                .store
                .resolve_mcp_remote_task(
                    &self.owner,
                    self.stored_session
                        .as_ref()
                        .ok_or_else(FailureCode::Profile.on_missing())?
                        .id,
                    self.server
                        .digest(&self.limits)
                        .map_err(FailureCode::McpIdentity.redact())?,
                    task_id,
                    persistence.clock.now_ms()?,
                )
                .await
                .map_err(RuntimeFailure::from_store)?,
        ))
    }

    async fn default_response(
        self: &Arc<Self>,
        method: &str,
        fields: &Map,
        id: McpRequestId,
    ) -> Result<(), RuntimeFailure> {
        let (kind, result) = if method == "ping"
            && fields
                .get("params")
                .is_none_or(|v| matches!(v, Value::Map(_)))
        {
            ("result", obj([])?)
        } else {
            (
                "error",
                obj([
                    (
                        "code",
                        Value::Integer(if method == "ping" {
                            -32602
                        } else {
                            -32601
                        }),
                    ),
                    ("message", Value::Text("Unsupported client request.".into())),
                ])?,
            )
        };
        self.send(obj([
            ("jsonrpc", Value::Text("2.0".into())),
            ("id", id.to_value()),
            (kind, result),
        ])?)
        .await
    }
}
