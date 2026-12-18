//! Replay only the saved reply. A transport failure cannot recall the handler.
use super::*;
use crate::mcp::client::interactions::Target;

impl Wire {
    pub(super) async fn await_callback(
        &self,
        host: &McpInteractionHost,
        context: &McpInteractionContext,
        request: &JsonDocument,
        deadline: Instant,
        receive: oneshot::Receiver<Result<McpStoredInteraction, RuntimeFailure>>,
    ) -> Result<(), RuntimeFailure> {
        let persistence = self
            .config
            .persistence
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let mut record = self
            .wait_for_work(context, deadline, receive, persistence)
            .await
            .ok();
        if record.is_none() {
            record = self
                .recover_reply(host, context, request, persistence)
                .await?;
        }
        self.respond(host, context, request, deadline, record).await
    }

    async fn wait_for_work(
        &self,
        context: &McpInteractionContext,
        deadline: Instant,
        mut receive: oneshot::Receiver<Result<McpStoredInteraction, RuntimeFailure>>,
        persistence: &McpClientPersistence,
    ) -> Result<McpStoredInteraction, RuntimeFailure> {
        loop {
            tokio::select! {
                biased;
                _ = context.cancellation.cancelled() => break Err(fail(FailureCode::Cancelled)),
                _ = tokio::time::sleep_until(deadline) => { context.cancellation.cancel(); break Err(fail(FailureCode::McpTimeout)); }
                result = &mut receive => break result.unwrap_or_else(|_| Err(fail(FailureCode::EffectUncertain))),
                _ = tokio::time::sleep(self.config.options.timing.callback_poll) => {
                    if matches!(persistence.store.mcp_interaction_state(&self.owner, context.interaction_id).await, Ok(Some(McpWorkState::Cancelled))) {
                        context.cancellation.cancel(); break Err(fail(FailureCode::Cancelled));
                    }
                }
            }
        }
    }

    async fn respond(
        &self,
        host: &McpInteractionHost,
        context: &McpInteractionContext,
        request: &JsonDocument,
        deadline: Instant,
        mut record: Option<McpStoredInteraction>,
    ) -> Result<(), RuntimeFailure> {
        if self.stop.is_cancelled() {
            return Ok(());
        }
        if matches!(self.owner.scope(), McpOwnerScope::Run(_))
            && record
                .as_ref()
                .is_some_and(|record| record.origin != context.origin)
        {
            record = None;
        }
        self.check_owner().await?;
        if let Some(record) = record {
            let raw = self.authorized_reply(host, &record)?;
            self.deliver_saved(record.id, raw, deadline).await
        } else {
            let error = rpc_error(-32602, "Client request was not admitted.", &self.limits)?;
            self.send_bytes(&response(request, Err(&error), &self.limits)?, None)
                .await
        }
    }

    async fn recover_reply(
        &self,
        host: &McpInteractionHost,
        context: &McpInteractionContext,
        request: &JsonDocument,
        persistence: &McpClientPersistence,
    ) -> Result<Option<McpStoredInteraction>, RuntimeFailure> {
        let mut record = host.record(&self.owner, context.interaction_id).await.ok();
        if let Some(previous) = &record
            && previous.reply.is_none()
        {
            let _ = persistence
                .store
                .cancel_mcp_work(&self.owner, previous.id, persistence.clock.now_ms()?)
                .await;
            let error = rpc_error(-32000, "Client interaction unavailable.", &self.limits)?;
            let raw = response(request, Err(&error), &self.limits)?;
            record = persistence
                .store
                .record_mcp_cancelled_reply(
                    &self.owner,
                    previous.id,
                    raw,
                    persistence.clock.now_ms()?,
                )
                .await
                .ok();
        }
        Ok(record)
    }

    fn authorized_reply<'a>(
        &self,
        host: &McpInteractionHost,
        record: &'a McpStoredInteraction,
    ) -> Result<&'a [u8], RuntimeFailure> {
        let raw = record
            .reply
            .as_ref()
            .ok_or_else(FailureCode::EffectUncertain.on_missing())?;
        let reply =
            JsonDocument::new(raw, &self.limits).map_err(FailureCode::McpProtocol.redact())?;
        host.authorize(
            self.owner.host(),
            &self.owner,
            Target {
                server: self
                    .server
                    .digest(&self.limits)
                    .map_err(FailureCode::McpIdentity.redact())?,
                record,
            },
            McpClientAction::Deliver,
            Some(&reply),
        )?;
        Ok(raw)
    }

    async fn deliver_saved(
        &self,
        id: Digest,
        raw: &[u8],
        deadline: Instant,
    ) -> Result<(), RuntimeFailure> {
        let persistence = self
            .config
            .persistence
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        for attempt in 0..2 {
            self.record_delivery(persistence, id, false).await?;
            match self.send_bytes(raw, None).await {
                Ok(()) => {
                    if matches!(self.transport, Transport::Http(_)) {
                        self.record_delivery(persistence, id, true).await?;
                    }
                    return Ok(());
                },
                Err(error) if attempt == 0 && self.retry_delivery(&error, deadline) => {},
                Err(_) => return Ok(()), // Saved uncertainty survives; never recall the handler.
            }
        }
        Ok(())
    }

    fn retry_delivery(&self, error: &RuntimeFailure, deadline: Instant) -> bool {
        matches!(self.transport, Transport::Http(_))
            && error.code() == FailureCode::McpTransport
            && !self.stop.is_cancelled()
            && Instant::now() < deadline
    }

    async fn record_delivery(
        &self,
        persistence: &McpClientPersistence,
        id: Digest,
        confirmed: bool,
    ) -> Result<(), RuntimeFailure> {
        persistence
            .store
            .record_mcp_delivery(&self.owner, id, confirmed, persistence.clock.now_ms()?)
            .await
            .map_err(RuntimeFailure::from_store)?;
        Ok(())
    }
}
