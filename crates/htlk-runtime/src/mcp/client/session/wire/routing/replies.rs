//! Validate correlation before decoding protected payloads. Late replies never revive a waiter.
use super::*;
type RpcResult = Result<JsonDocument, McpRpcError>;
impl Wire {
    pub(super) async fn response(
        &self,
        fields: &Map,
        bytes: &[u8],
        associated: Option<&McpRequestId>,
        allow_response: bool,
    ) -> Result<(), RuntimeFailure> {
        let id = correlate(fields, associated, allow_response)?;
        if !self.waiting(&id, bytes)? {
            return Ok(());
        }
        let (result, raw_result) = self.payload(fields, bytes)?;
        let request = self
            .pending
            .lock()
            .map_err(|_| fail(FailureCode::Invariant))?
            .remove(&id);
        if let Some(request) = request {
            self.deliver(id, request, result, raw_result).await?;
        }
        Ok(())
    }
    fn waiting(&self, id: &McpRequestId, bytes: &[u8]) -> Result<bool, RuntimeFailure> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| fail(FailureCode::Invariant))?;
        if let Some(request) = pending.get(id) {
            JsonDocument::new(bytes, &request.limits)
                .map_err(|_| fail(FailureCode::McpProtocol))?;
            if !request.sent.load(Ordering::Acquire) {
                return Err(fail(FailureCode::McpProtocol));
            }
        } else if !matches!(id, McpRequestId::Integer(id) if *id > 0 && (*id as u64) < self.next.load(Ordering::Relaxed))
        {
            return Err(fail(FailureCode::McpProtocol));
        } else {
            // No waiting request can consume this late/duplicate payload.
            return Ok(false);
        }
        Ok(true)
    }
    fn payload(
        &self,
        fields: &Map,
        bytes: &[u8],
    ) -> Result<(RpcResult, Option<Vec<u8>>), RuntimeFailure> {
        let (result, raw_result) = if fields.get("result").is_some() {
            let raw = payload::member(bytes, "result", &self.limits)?;
            (
                Ok(JsonDocument::new(raw, &self.limits)
                    .map_err(|_| fail(FailureCode::McpProtocol))?),
                Some(raw.to_vec()),
            )
        } else {
            (
                Err(McpRpcError::from_bytes(
                    payload::member(bytes, "error", &self.limits)?,
                    &self.limits,
                )?),
                None,
            )
        };
        Ok((result, raw_result))
    }
    async fn deliver(
        &self,
        id: McpRequestId,
        mut request: PendingRequest,
        result: RpcResult,
        raw_result: Option<Vec<u8>>,
    ) -> Result<(), RuntimeFailure> {
        self.finish_target(&request, &result);
        let task_progress = self.take_task_progress(&id, &mut request);
        self.finish_subscription(request.subscription, Some(&result), true);
        let mut observed = ObservedReply {
            sender: Some(request.reply),
            reply: Some(McpClientReply::correlated(result, raw_result)),
            registering_urls: false,
            registering_tasks: request.task_key.is_some(),
        };
        let reply = observed.reply.as_mut().expect("observed reply");
        reply.request_id = Some(id.clone());
        if let Some(key) = request.task_key {
            self.register_task(reply, &id, key, task_progress, request.deadline)
                .await;
        } else if request.task_creation {
            self.observe_task(reply, &id, task_progress)?;
        }
        self.register_urls(
            &mut observed,
            &id,
            request.context.as_ref(),
            request.deadline,
        )
        .await
    }
    fn finish_target(&self, request: &PendingRequest, result: &RpcResult) {
        if let Some((task_id, final_result)) = &request.task_target
            && let Ok(document) = result
        {
            let terminal = McpTaskState::from_document(document.clone(), &self.limits)
                .is_ok_and(|s| s.task_id() == task_id && s.status().is_terminal());
            let final_result = *final_result
                && crate::validate_mcp_tool_result(document, &self.limits).is_ok()
                && mcp_related_task_id(document.value()).ok().flatten() == Some(task_id.as_str());
            if final_result || terminal {
                self.finish_task_progress(task_id);
            }
        }
    }
}
fn correlate(
    fields: &Map,
    associated: Option<&McpRequestId>,
    allow_response: bool,
) -> Result<McpRequestId, RuntimeFailure> {
    let id = McpRequestId::from_value(get(fields, "id")?)?;
    if !allow_response || associated.is_some_and(|expected| expected != &id) {
        return Err(fail(FailureCode::McpProtocol));
    }
    check_shape(fields)?;
    Ok(id)
}
fn check_shape(fields: &Map) -> Result<(), RuntimeFailure> {
    match (fields.get("result"), fields.get("error")) {
        (Some(Value::Map(_)), None) => {}
        (None, Some(Value::Map(error)))
            if matches!(error.get("code"), Some(Value::Integer(_)))
                && matches!(error.get("message"), Some(Value::Text(_))) => {}
        _ => return Err(fail(FailureCode::McpProtocol)),
    }
    Ok(())
}
