//! Independent ingress capacity for cancellation and deduplication of live waits.
use super::*;
#[cfg(test)]
mod tests;
use tokio::sync::OwnedSemaphorePermit;

impl Wire {
    pub(in crate::mcp::client::session::wire) fn start_task_control(
        self: &Arc<Self>,
        request: JsonDocument,
    ) -> Result<(), RuntimeFailure> {
        let fields = as_map(request.value())?;
        let method = as_text(get(fields, "method")?)?;
        let resources = self.control_capacity(&request, method)?;
        let request_id = McpRequestId::from_value(get(fields, "id")?)?;
        let token = Arc::new(McpCancellation::linked(&self.stop));
        if resources.waiting && !self.register_wait(&request_id, &request, &token)? {
            return Ok(());
        }
        self.spawn_control(request, request_id, token, resources);
        Ok(())
    }

    fn control_capacity(
        &self,
        request: &JsonDocument,
        method: &str,
    ) -> Result<Resources, RuntimeFailure> {
        let cancelling = method == "tasks/cancel";
        if cancelling && request.as_bytes().len() > self.config.options.cancel_request_bytes {
            return Err(fail(FailureCode::Budget));
        }
        let capacity = if cancelling {
            &self.task_cancel_controls
        } else {
            &self.task_controls
        };
        let permit = capacity
            .clone()
            .try_acquire_owned()
            .map_err(FailureCode::Budget.redact())?;
        let memory = if cancelling {
            None
        } else {
            Some(
                self.reserve(
                    request
                        .as_bytes()
                        .len()
                        .saturating_add(self.limits.max_document_bytes.saturating_mul(2)),
                )?,
            )
        };
        Ok(Resources {
            _permit: permit,
            _memory: memory,
            cancelling,
            waiting: method == "tasks/result",
        })
    }

    fn register_wait(
        &self,
        request_id: &McpRequestId,
        request: &JsonDocument,
        token: &Arc<McpCancellation>,
    ) -> Result<bool, RuntimeFailure> {
        let mut waits = self
            .task_waits
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        if let Some((digest, _)) = waits.get(request_id) {
            return if *digest == request.digest() {
                Ok(false)
            } else {
                Err(fail(FailureCode::McpProtocol))
            };
        }
        waits.insert(request_id.clone(), (request.digest(), token.clone()));
        Ok(true)
    }

    fn spawn_control(
        self: &Arc<Self>,
        request: JsonDocument,
        request_id: McpRequestId,
        token: Arc<McpCancellation>,
        resources: Resources,
    ) {
        let wire = self.clone();
        tokio::spawn(async move {
            let result = wire.control(&request, token, resources.cancelling).await;
            if resources.waiting
                && let Ok(mut waits) = wire.task_waits.lock()
            {
                waits.remove(&request_id);
            }
            if result.is_err() && !wire.stop.is_cancelled() {
                wire.end(McpSessionEnd::CallbackFailure);
            }
            drop(resources);
        });
    }

    async fn control(
        &self,
        request: &JsonDocument,
        token: Arc<McpCancellation>,
        cancelling: bool,
    ) -> Result<(), RuntimeFailure> {
        let wire = self;
        let receiver = self.task_receiver()?;
        let session = wire
            .stored_session
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        if let Some(reply) = receiver
            .handle_request(
                &wire.owner,
                wire.server
                    .digest(&wire.limits)
                    .map_err(FailureCode::McpIdentity.redact())?,
                session.id,
                request,
                token,
            )
            .await?
        {
            self.send_control_reply(reply, cancelling).await?;
        }
        Ok(())
    }

    fn task_receiver(&self) -> Result<McpTaskReceiver, RuntimeFailure> {
        McpTaskReceiver::new(
            (*self.config).clone(),
            self.config
                .task_receiver
                .ok_or_else(FailureCode::Profile.on_missing())?,
        )
    }

    async fn send_control_reply(
        &self,
        reply: JsonDocument,
        cancelling: bool,
    ) -> Result<(), RuntimeFailure> {
        if cancelling && reply.as_bytes().len() > self.config.options.cancel_reply_bytes {
            return Err(fail(FailureCode::Budget));
        }
        self.check_owner().await?;
        self.send_bytes(reply.as_bytes(), None).await?;
        Ok(())
    }
}

struct Resources {
    _permit: OwnedSemaphorePermit,
    _memory: Option<OwnedSemaphorePermit>,
    cancelling: bool,
    waiting: bool,
}
