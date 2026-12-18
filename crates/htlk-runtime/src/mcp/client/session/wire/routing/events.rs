//! Notification admission, cancellation signals and bounded delivery to host observers.
use super::*;

impl Wire {
    pub(super) async fn incoming_event(
        self: &Arc<Self>,
        method: &str,
        document: &JsonDocument,
        fields: &Map,
        associated: Option<&McpRequestId>,
        size: usize,
    ) -> Result<(), RuntimeFailure> {
        if method == "notifications/elicitation/complete" {
            return self.complete_url(document).await;
        }
        let notification = self.notification(method, document, associated)?;
        let params = fields.get("params").cloned().unwrap_or(obj([])?);
        if !matches!(params, Value::Map(_)) {
            return Err(fail(FailureCode::McpProtocol));
        }
        if method == "notifications/cancelled" {
            self.cancel_incoming(as_map(&params)?);
        }
        let params = JsonDocument::from_value(&params, &self.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        self.queue_event(method, params, notification, size)
    }

    fn queue_event(
        &self,
        method: &str,
        params: JsonDocument,
        notification: Option<McpNotification>,
        size: usize,
    ) -> Result<(), RuntimeFailure> {
        if self.config.events.is_some() {
            let reservation = self.reserve(size).inspect_err(|_| {
                self.end(McpSessionEnd::EventOverflow);
            })?;
            self.events
                .try_send((method.into(), params, notification, reservation))
                .map_err(|_| {
                    self.end(McpSessionEnd::EventOverflow);
                    fail(FailureCode::McpTransport)
                })?;
        }
        Ok(())
    }

    fn cancel_incoming(&self, params: &Map) {
        let Some(id) = params
            .get("requestId")
            .and_then(|v| McpRequestId::from_value(v).ok())
        else {
            return;
        };
        if let Some(signal) = self
            .task_waits
            .lock()
            .ok()
            .and_then(|waits| waits.get(&id).map(|(_, signal)| signal.clone()))
        {
            signal.cancel();
        }
        if !self
            .accepted_callbacks
            .lock()
            .is_ok_and(|accepted| accepted.contains(&id))
            && let Ok(incoming) = self.incoming.lock()
            && let Some((_, signal)) = incoming.get(&id)
        {
            signal.cancel();
        }
    }

    async fn complete_url(&self, document: &JsonDocument) -> Result<(), RuntimeFailure> {
        let elicitation = validate_url_completion(document)?;
        if self
            .config
            .handler(McpClientService::ElicitationUrl)
            .is_none()
        {
            return Ok(());
        }
        let completion = self.record_completion(elicitation).await?;
        if let McpUrlCompletion::Recorded { interaction_id } = completion {
            self.url_event("htlk/url_completed", interaction_id)?;
        }
        Ok(())
    }

    async fn record_completion(
        &self,
        elicitation: &str,
    ) -> Result<McpUrlCompletion, RuntimeFailure> {
        let persistence = self
            .config
            .persistence
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let session = self
            .stored_session
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let server = self
            .server
            .digest(&self.limits)
            .map_err(FailureCode::McpIdentity.redact())?;
        let completion = persistence
            .store
            .complete_mcp_url_interaction(
                &self.owner,
                server,
                session.id,
                elicitation,
                persistence.clock.now_ms()?,
            )
            .await
            .map_err(RuntimeFailure::from_store)?;
        Ok(completion)
    }
}
