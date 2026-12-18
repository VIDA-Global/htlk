//! Durable host callbacks execute away from the continuously receiving I/O owner.
use super::*;
use crate::mcp::client::interactions::{response, rpc_error};
use crate::store::{McpStoredInteraction, McpWorkClaim, McpWorkState};

mod attribution;
mod delivery;
mod execution;
#[cfg(test)]
mod tests;
use crate::store::McpRemoteTaskRecord;
use tokio::time::Instant;

pub(super) struct Callback {
    pub(super) host: McpInteractionHost,
    pub(super) context: McpInteractionContext,
    pub(super) request: JsonDocument,
    pub(super) raw: Vec<u8>,
    pub(super) deadline: Instant,
    pub(super) reservation: tokio::sync::OwnedSemaphorePermit,
}

impl Wire {
    pub(super) fn callback_supported(&self, method: &str) -> bool {
        let has = |service| self.config.handler(service).is_some();
        match method {
            "sampling/createMessage" => has(McpClientService::Sampling),
            "elicitation/create" => {
                has(McpClientService::ElicitationForm) || has(McpClientService::ElicitationUrl)
            },
            "roots/list" => has(McpClientService::Roots),
            _ => false,
        }
    }

    pub(super) fn start_callback(
        self: &Arc<Self>,
        request: JsonDocument,
        raw: Vec<u8>,
        request_id: McpRequestId,
        associated: Option<McpRequestId>,
        related: Option<McpRemoteTaskRecord>,
    ) -> Result<(), RuntimeFailure> {
        let (persistence, id) = self.callback_identity(&request_id)?;
        let scope = self.scope(associated, related.as_ref(), persistence)?;
        if !self.register_callback(&request_id, &request, id, &scope.token)? {
            return Ok(());
        }
        let reservation = self.reserve(self.limits.max_document_bytes.saturating_mul(3))?;
        let host = McpInteractionHost::new((*self.config).clone())?;
        let deadline = scope.deadline;
        let context = self.context(scope, id, request_id, related.as_ref(), persistence)?;
        self.dispatch(Callback {
            host,
            context,
            request,
            raw,
            deadline,
            reservation,
        })
    }

    fn callback_identity(
        &self,
        request_id: &McpRequestId,
    ) -> Result<(&McpClientPersistence, Digest), RuntimeFailure> {
        let persistence = self
            .config
            .persistence
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let session = self
            .stored_session
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let id = persistence
            .store
            .mcp_interaction_id(session.id, request_id)
            .map_err(RuntimeFailure::from_store)?;
        Ok((persistence, id))
    }

    fn dispatch(self: &Arc<Self>, callback: Callback) -> Result<(), RuntimeFailure> {
        if let Some(receiver) = self.receiver_for(&callback.request)? {
            self.start_task_callback(callback, receiver);
            return Ok(());
        }
        self.submit_callback(callback)
    }

    fn register_callback(
        self: &Arc<Self>,
        request_id: &McpRequestId,
        request: &JsonDocument,
        id: Digest,
        token: &Arc<McpCancellation>,
    ) -> Result<bool, RuntimeFailure> {
        let mut incoming = self
            .incoming
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        if let Some((digest, _)) = incoming.get(request_id) {
            if *digest != request.digest() {
                return Err(fail(FailureCode::McpProtocol));
            }
            if self
                .accepted_callbacks
                .lock()
                .map_err(FailureCode::Invariant.redact())?
                .contains(request_id)
            {
                self.replay_task_acceptance(request.clone(), id)?;
            }
            return Ok(false);
        }
        if incoming.len() >= self.config.limits.callbacks {
            self.end(McpSessionEnd::CallbackOverflow);
            return Err(fail(FailureCode::Budget));
        }
        incoming.insert(request_id.clone(), (request.digest(), token.clone()));
        Ok(true)
    }

    fn receiver_for(
        &self,
        request: &JsonDocument,
    ) -> Result<Option<McpTaskReceiver>, RuntimeFailure> {
        if let Some(settings) = self.config.task_receiver {
            let receiver = McpTaskReceiver::new((*self.config).clone(), settings)?;
            let fields = as_map(request.value())?;
            let method = as_text(get(fields, "method")?)?;
            if receiver.supports(method)
                && fields
                    .get("params")
                    .and_then(|p| as_map(p).ok())
                    .is_some_and(|p| p.get("task").is_some())
            {
                return Ok(Some(receiver));
            }
        }
        Ok(None)
    }

    fn submit_callback(self: &Arc<Self>, callback: Callback) -> Result<(), RuntimeFailure> {
        let Callback {
            host,
            context,
            request,
            raw,
            deadline,
            reservation,
        } = callback;
        let request_id = context.request_id.clone();
        let work_context = context.clone();
        let work_request = request.clone();
        let work_host = host.clone();
        let wire = self.clone();
        let receive = self
            .executors
            .callbacks
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?
            .submit(async move {
                wire.run_callback(work_host, work_context, work_request, raw)
                    .await
            })
            .inspect_err(|_| self.end(McpSessionEnd::CallbackOverflow))?;
        let wire = self.clone();
        tokio::spawn(async move {
            let _reservation = reservation;
            let result = wire
                .await_callback(&host, &context, &request, deadline, receive)
                .await;
            if result.is_err() && !wire.stop.is_cancelled() {
                wire.end(McpSessionEnd::CallbackFailure);
            }
            if let Ok(mut incoming) = wire.incoming.lock() {
                incoming.remove(&request_id);
            }
            wire.clear_progress(&request_id);
        });
        Ok(())
    }
}
