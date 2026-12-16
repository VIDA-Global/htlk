//! Preserve the correlated reply while independently recording task and URL evidence.
use super::super::notifications::ProgressLease;
use super::*;
use crate::mcp::client::interactions::Source;
use crate::store::McpRemoteTaskAddress;
use tokio::time::Instant;
struct Registration<'a> {
    id: &'a McpRequestId,
    key: Digest,
    reply: &'a McpClientReply,
    task_progress: Option<ProgressLease>,
    progress_task: Option<String>,
}
impl Wire {
    pub(super) async fn register_task(
        &self,
        reply: &mut McpClientReply,
        id: &McpRequestId,
        key: Digest,
        task_progress: Option<ProgressLease>,
        deadline: Instant,
    ) {
        let mut registration = Registration {
            id,
            key,
            reply,
            task_progress,
            progress_task: None,
        };
        let status = tokio::time::timeout_at(deadline, self.persist_task(&mut registration))
            .await
            .unwrap_or_else(|_| Err(fail(FailureCode::McpTimeout)));
        if status.is_err()
            && let Some(task) = registration.progress_task
        {
            self.finish_task_progress(&task);
        }
        reply.task_registration = Some(status);
    }
    async fn persist_task(
        &self,
        registration: &mut Registration<'_>,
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
        let key = registration.key;
        let reply = registration.reply;
        if let Ok(Ok(document)) = &reply.result {
            let state = self.task_state(document)?;
            // A concurrent idle stream can report progress while
            // durable acceptance is being stored. Preserve the
            // actual request's token/cursor across that await;
            // this observation grants no task-adoption authority.
            registration.progress_task = Some(state.task_id().to_owned());
            self.install_task_progress(registration.id, registration.task_progress.take(), &state);
            self.accept_task(session.id, key, state, reply, persistence)
                .await?;
        } else if let Ok(Err(error)) = &reply.result {
            persistence
                .store
                .record_mcp_remote_task_create_error(
                    &self.owner,
                    McpRemoteTaskAddress {
                        session: session.id,
                        server: self
                            .server
                            .digest(&self.limits)
                            .map_err(FailureCode::McpIdentity.redact())?,
                        key,
                    },
                    error.as_bytes().to_vec(),
                    persistence.clock.now_ms()?,
                )
                .await
                .map_err(RuntimeFailure::from_store)?;
        }
        Ok(())
    }
    fn task_state(&self, document: &JsonDocument) -> Result<McpTaskState, RuntimeFailure> {
        let task = as_map(document.value())?
            .get("task")
            .ok_or_else(FailureCode::McpProtocol.on_missing())?;
        let state = McpTaskState::from_document(
            JsonDocument::from_value(task, &self.limits)
                .map_err(FailureCode::McpProtocol.redact())?,
            &self.limits,
        )
        .map_err(FailureCode::McpProtocol.redact())?;
        Ok(state)
    }
    async fn accept_task(
        &self,
        session: Digest,
        key: Digest,
        state: McpTaskState,
        reply: &McpClientReply,
        persistence: &McpClientPersistence,
    ) -> Result<(), RuntimeFailure> {
        persistence
            .store
            .accept_mcp_remote_task(
                &self.owner,
                McpRemoteTaskAddress {
                    session,
                    server: self
                        .server
                        .digest(&self.limits)
                        .map_err(FailureCode::McpIdentity.redact())?,
                    key,
                },
                state,
                reply
                    .raw_result
                    .clone()
                    .ok_or_else(FailureCode::McpProtocol.on_missing())?,
                persistence.clock.now_ms()?,
            )
            .await
            .map_err(RuntimeFailure::from_store)?;
        Ok(())
    }
    pub(super) fn observe_task(
        &self,
        reply: &McpClientReply,
        id: &McpRequestId,
        mut task_progress: Option<ProgressLease>,
    ) -> Result<(), RuntimeFailure> {
        if let Ok(Ok(document)) = &reply.result
            && let Some(task) = as_map(document.value())?.get("task")
            && let Ok(state) = McpTaskState::from_document(
                JsonDocument::from_value(task, &self.limits)
                    .map_err(FailureCode::McpProtocol.redact())?,
                &self.limits,
            )
        {
            self.install_task_progress(id, task_progress.take(), &state);
        }
        Ok(())
    }
    pub(super) async fn register_urls(
        &self,
        observed: &mut ObservedReply,
        id: &McpRequestId,
        context: Option<&McpAttemptContext>,
        deadline: Instant,
    ) -> Result<(), RuntimeFailure> {
        let reply = observed.reply.as_mut().expect("observed reply");
        if let Ok(Err(error)) = &reply.result
            && error.code() == -32042
            && self.initialization.get().is_some()
        {
            observed.registering_urls = true;
            let registration = self.url_registration(id, error, context);
            let registered = tokio::time::timeout_at(deadline, registration)
                .await
                .unwrap_or_else(|_| Err(fail(FailureCode::Timeout)));
            if let Err(error) = &registered {
                // Correlated error/delivery remain intact even when policy,
                // validation, storage or event admission independently fails.
                let _ = self.local_event(
                    "htlk/url_registration_failed",
                    obj([
                        ("request_id", id.to_value()),
                        ("code", Value::Text(error.code().as_str().into())),
                    ])?,
                );
            }
            reply.url_interactions = Some(registered);
        }
        Ok(())
    }
    async fn url_registration(
        &self,
        id: &McpRequestId,
        error: &McpRpcError,
        context: Option<&McpAttemptContext>,
    ) -> Result<Vec<Digest>, RuntimeFailure> {
        let session = self
            .stored_session
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let server = self
            .server
            .digest(&self.limits)
            .map_err(FailureCode::McpIdentity.redact())?;
        let host = McpInteractionHost::new((*self.config).clone())?;
        let ids = host
            .receive_url_required(
                Source {
                    owner: &self.owner,
                    server,
                    session: session.id,
                },
                id.clone(),
                error,
                context,
            )
            .await?;
        for id in &ids {
            self.url_event("htlk/url_interaction", *id)?;
        }
        Ok(ids)
    }
}
