//! Record delivery intent before the first send and any eligible HTTP retry.
use super::*;
use crate::mcp::client::interactions::Target;
use crate::store::McpReceiverSession;
struct Delivery<'a> {
    persistence: &'a McpClientPersistence,
    server: Digest,
    session: Digest,
    task: &'a str,
}
impl Wire {
    pub(in crate::mcp::client::session::wire) fn replay_task_acceptance(
        self: &Arc<Self>,
        request: JsonDocument,
        interaction: Digest,
    ) -> Result<(), RuntimeFailure> {
        let memory = self.reserve(
            request
                .as_bytes()
                .len()
                .saturating_add(self.limits.max_document_bytes.saturating_mul(2)),
        )?;
        let permit = self
            .task_controls
            .clone()
            .try_acquire_owned()
            .map_err(FailureCode::Budget.redact())?;
        let wire = self.clone();
        tokio::spawn(async move {
            let (_permit, _memory) = (permit, memory);
            let _ = async {
                let receiver = McpTaskReceiver::new(
                    (*wire.config).clone(),
                    wire.config
                        .task_receiver
                        .ok_or_else(FailureCode::Profile.on_missing())?,
                )?;
                let session = wire
                    .stored_session
                    .as_ref()
                    .ok_or_else(FailureCode::Profile.on_missing())?;
                let server = wire
                    .server
                    .digest(&wire.limits)
                    .map_err(FailureCode::McpIdentity.redact())?;
                if let Some(acceptance) = receiver
                    .accept(&wire.owner, server, session.id, interaction, &request)
                    .await?
                {
                    wire.send_task_acceptance(&request, &acceptance).await?;
                }
                Ok::<_, RuntimeFailure>(())
            }
            .await;
        });
        Ok(())
    }

    pub(super) async fn send_task_acceptance(
        &self,
        request: &JsonDocument,
        acceptance: &McpReceivedTaskAcceptance,
    ) -> Result<(), RuntimeFailure> {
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
        let host = McpInteractionHost::new((*self.config).clone())?;
        let record = host
            .record(&self.owner, acceptance.task.interaction_id())
            .await?;
        host.authorize(
            self.owner.host(),
            &self.owner,
            Target {
                server,
                record: &record,
            },
            McpClientAction::Deliver,
            Some(&acceptance.result),
        )?;
        let raw = response(request, Ok(&acceptance.result), &self.limits)?;
        let delivery = Delivery {
            persistence,
            session: session.id,
            server,
            task: acceptance.task.task_id(),
        };
        self.deliver_acceptance(&raw, delivery).await
    }
    async fn deliver_acceptance(
        &self,
        raw: &[u8],
        delivery: Delivery<'_>,
    ) -> Result<(), RuntimeFailure> {
        for attempt in 0..2 {
            self.check_owner().await?;
            self.mark_acceptance(&delivery, false).await?;
            match self.send_bytes(raw, None).await {
                Ok(()) => {
                    if matches!(self.transport, Transport::Http(_)) {
                        return self.mark_acceptance(&delivery, true).await;
                    }
                    return Ok(());
                }
                Err(error)
                    if attempt == 0
                        && matches!(self.transport, Transport::Http(_))
                        && error.code() == FailureCode::McpTransport => {}
                Err(error) => return Err(error),
            }
        }
        Err(fail(FailureCode::McpTransport))
    }
    async fn mark_acceptance(
        &self,
        delivery: &Delivery<'_>,
        confirmed: bool,
    ) -> Result<(), RuntimeFailure> {
        let persistence = delivery.persistence;
        persistence
            .store
            .record_mcp_received_task_acceptance_delivery(
                &self.owner,
                McpReceiverSession {
                    session: delivery.session,
                    server: delivery.server,
                },
                delivery.task,
                confirmed,
                persistence.clock.now_ms()?,
            )
            .await
            .map_err(RuntimeFailure::from_store)?;
        Ok(())
    }
}
