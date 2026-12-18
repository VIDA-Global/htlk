//! Task admission/control never occupies the sole reader or a waiting handler's
//! execution worker. SQLite is the source of truth for cancellation and replay.
use super::*;
use crate::mcp::client::interactions::Source;
use crate::mcp::client::interactions::{response, rpc_error};

mod acceptance;
mod control;
use crate::store::McpStoredInteraction;
use callbacks::Callback;
struct Accepted<'a> {
    persistence: &'a McpClientPersistence,
    record: McpStoredInteraction,
    acceptance: McpReceivedTaskAcceptance,
    session: Digest,
    server: Digest,
}
impl Wire {
    pub(super) fn start_task_callback(
        self: &Arc<Self>,
        callback: Callback,
        receiver: McpTaskReceiver,
    ) {
        let wire = self.clone();
        tokio::spawn(async move {
            let mut callback = callback;
            let result = wire.execute_task(&mut callback, receiver).await;
            let context = &callback.context;
            if result.is_err() && !wire.stop.is_cancelled() {
                wire.end(McpSessionEnd::CallbackFailure);
            }
            if let Ok(mut incoming) = wire.incoming.lock() {
                incoming.remove(&context.request_id);
            }
            wire.clear_progress(&context.request_id);
        });
    }
    async fn execute_task(
        self: &Arc<Self>,
        callback: &mut Callback,
        receiver: McpTaskReceiver,
    ) -> Result<(), RuntimeFailure> {
        let accepted = self.admit_task(callback, receiver).await?;
        let Accepted {
            persistence,
            record,
            acceptance,
            session,
            server,
        } = accepted;
        let Callback {
            host,
            context,
            request,
            raw,
            deadline,
            ..
        } = callback;
        let wire = self;
        // A saved intent can only be reconciled, never dispatched again.
        if record.state != crate::store::McpWorkState::Pending {
            return Ok(());
        }
        let raw = std::mem::take(raw);
        let worker_wire = wire.clone();
        let worker_host = host.clone();
        let worker_context = context.clone();
        let worker_request = request.clone();
        let submitted = wire
            .executors
            .callbacks
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?
            .submit(async move {
                worker_wire
                    .run_callback(worker_host, worker_context, worker_request, raw)
                    .await
            });
        let receive = match submitted {
            Ok(receive) => receive,
            Err(_) => {
                return self.reject_overflow(host, &record).await;
            }
        };
        tokio::pin!(receive);
        loop {
            tokio::select! {
                biased;
                _ = wire.stop.cancelled() => { context.cancellation.cancel(); return Ok(()); }
                _ = tokio::time::sleep_until(*deadline) => {
                    // Synchronize deadline failure before cancelling the
                    // worker; its unknown work reservation is retained.
                    let _ = persistence.store.mcp_received_task(&wire.owner, session, server, acceptance.task.task_id(), persistence.clock.now_ms()?).await;
                    context.cancellation.cancel();
                    let _ = persistence.store.cancel_mcp_work(&wire.owner, record.id, persistence.clock.now_ms()?).await;
                    return Ok(());
                }
                _ = &mut receive => return Ok(()),
                _ = tokio::time::sleep(wire.config.options.timing.task_poll) => {
                    if matches!(persistence.store.mcp_interaction_state(&wire.owner, record.id).await, Ok(Some(crate::store::McpWorkState::Cancelled))) {
                        context.cancellation.cancel(); return Ok(());
                    }
                }
            }
        }
    }
    async fn reject_overflow(
        &self,
        host: &McpInteractionHost,
        record: &McpStoredInteraction,
    ) -> Result<(), RuntimeFailure> {
        let error = rpc_error(
            -32000,
            "Client task execution capacity exhausted.",
            &self.limits,
        )?;
        let outcome = McpServiceOutcome::failure(McpWorkDelivery::NotStarted, error);
        host.finish(&self.owner, record, outcome).await?;
        Ok(())
    }
    async fn admit_task(
        &self,
        callback: &mut Callback,
        receiver: McpTaskReceiver,
    ) -> Result<Accepted<'_>, RuntimeFailure> {
        let Callback {
            host,
            context,
            request,
            raw,
            ..
        } = callback;
        let wire = self;
        validate_client_request(request, &wire.config, &wire.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        let session = wire
            .stored_session
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let persistence = wire
            .config
            .persistence
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let server = wire
            .server
            .digest(&wire.limits)
            .map_err(FailureCode::McpIdentity.redact())?;
        let record = host
            .receive(
                Source {
                    owner: &wire.owner,
                    server,
                    session: session.id,
                },
                context,
                raw.clone(),
            )
            .await?;
        let acceptance = self
            .accept_task_callback(receiver, session.id, server, record.id, callback)
            .await?;
        Ok(Accepted {
            persistence,
            record,
            acceptance,
            session: session.id,
            server,
        })
    }
    async fn accept_task_callback(
        &self,
        receiver: McpTaskReceiver,
        session: Digest,
        server: Digest,
        interaction: Digest,
        callback: &mut Callback,
    ) -> Result<McpReceivedTaskAcceptance, RuntimeFailure> {
        let Callback {
            context, request, ..
        } = callback;
        let acceptance = receiver
            .accept(&self.owner, server, session, interaction, request)
            .await?
            .ok_or_else(FailureCode::McpProtocol.on_missing())?;
        context.task_id = Some(acceptance.task.task_id().to_owned());
        self.accepted_callbacks
            .lock()
            .map_err(FailureCode::Invariant.redact())?
            .insert(context.request_id.clone());
        self.send_task_acceptance(request, &acceptance).await?;
        Ok(acceptance)
    }
}
