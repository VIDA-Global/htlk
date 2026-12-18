//! Reconcile durable callback claims before running an authorized service handler.
use super::*;
use crate::mcp::client::interactions::Source;
use crate::mcp::client::interactions::Target;
impl Wire {
    pub(in crate::mcp::client::session::wire) async fn run_callback(
        self: &Arc<Self>,
        host: McpInteractionHost,
        mut context: McpInteractionContext,
        request: JsonDocument,
        raw: Vec<u8>,
    ) -> Result<McpStoredInteraction, RuntimeFailure> {
        if context.cancellation.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        let kind = validate_client_request(&request, &self.config, &self.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        let (record, url_id) = self
            .receive_callback(&host, &mut context, kind, raw)
            .await?;
        if context.cancellation.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        let record = match host.begin(&self.owner, record.id).await {
            Ok(McpWorkClaim::Started(record)) => record,
            Ok(McpWorkClaim::Existing(record)) if record.reply.is_some() => return Ok(record),
            Ok(McpWorkClaim::Existing(_)) => return Err(fail(FailureCode::EffectUncertain)),
            Err(error) => {
                let outcome = McpServiceOutcome::failure(
                    McpWorkDelivery::NotStarted,
                    rpc_error(-32000, "Client work was not admitted.", &self.limits)?,
                );
                return host
                    .finish(&self.owner, &record, outcome)
                    .await
                    .map_err(|_| error);
            }
        };
        self.dispatch_callback(&host, &mut context, &record, (kind, url_id), &request)
            .await
    }
    async fn receive_callback(
        &self,
        host: &McpInteractionHost,
        context: &mut McpInteractionContext,
        kind: McpIncomingKind,
        raw: Vec<u8>,
    ) -> Result<(McpStoredInteraction, Option<Digest>), RuntimeFailure> {
        let session = self
            .stored_session
            .as_ref()
            .ok_or_else(FailureCode::Profile.on_missing())?;
        let server = self
            .server
            .digest(&self.limits)
            .map_err(FailureCode::McpIdentity.redact())?;
        let record = host
            .receive(
                Source {
                    owner: &self.owner,
                    server,
                    session: session.id,
                },
                context,
                raw,
            )
            .await?;
        let url_id = self.track_url(kind, server, session.id, record.id).await?;
        context.labels = record.labels.clone();
        context.deadline_ms = record.deadline_ms;
        context.origin = record.origin.clone();
        context.parent_interaction = record.parent_interaction;
        context.depth = record.depth;
        host.authorize(
            self.owner.host(),
            &self.owner,
            Target {
                server,
                record: &record,
            },
            McpClientAction::Dispatch,
            None,
        )?;
        Ok((record, url_id))
    }
    async fn track_url(
        &self,
        kind: McpIncomingKind,
        server: Digest,
        session: Digest,
        interaction: Digest,
    ) -> Result<Option<Digest>, RuntimeFailure> {
        let url_id = if kind == McpIncomingKind::Url {
            let persistence = self
                .config
                .persistence
                .as_ref()
                .ok_or_else(FailureCode::Profile.on_missing())?;
            Some(
                persistence
                    .store
                    .track_mcp_url_callback(
                        &self.owner,
                        crate::store::McpUrlCallback {
                            server,
                            session,
                            callback: interaction,
                        },
                        persistence.clock.now_ms()?,
                        self.config.limits.requests_per_session,
                    )
                    .await
                    .map_err(RuntimeFailure::from_store)?,
            )
        } else {
            None
        };
        Ok(url_id)
    }
    async fn dispatch_callback(
        self: &Arc<Self>,
        host: &McpInteractionHost,
        context: &mut McpInteractionContext,
        record: &McpStoredInteraction,
        service: (McpIncomingKind, Option<Digest>),
        request: &JsonDocument,
    ) -> Result<McpStoredInteraction, RuntimeFailure> {
        let (kind, url_id) = service;
        context.work = Some(McpHostWork::new(
            host.clone(),
            self.owner.clone(),
            record.clone(),
            context.cancellation.clone(),
            self.session(),
        ));
        if context.cancellation.is_cancelled() {
            return Err(fail(FailureCode::Cancelled));
        }
        self.interaction_event(record, kind, url_id)?;
        let service = service_for(kind, request)?;
        let handler = self
            .config
            .handler(service)
            .ok_or_else(FailureCode::Profile.on_missing())?;
        context.progress = self.progress_reporter(request, context)?;
        let outcome = handler.handle(context, request).await;
        self.clear_progress(&context.request_id);
        if context.cancellation.is_cancelled()
            && let Some(persistence) = &self.config.persistence
            && let Ok(now) = persistence.clock.now_ms()
        {
            let _ = persistence
                .store
                .cancel_mcp_work(&self.owner, record.id, now)
                .await;
        }
        host.finish(&self.owner, record, outcome).await
    }
    fn interaction_event(
        &self,
        record: &McpStoredInteraction,
        kind: McpIncomingKind,
        url_id: Option<Digest>,
    ) -> Result<(), RuntimeFailure> {
        if self.config.events.is_none() {
            return Ok(());
        }
        let mut fields = vec![
            ("interaction_id", Value::Text(record.id.to_string())),
            (
                "request_digest",
                Value::Text(record.request_digest.to_string()),
            ),
            (
                "kind",
                Value::Text(
                    match kind {
                        McpIncomingKind::Sampling => "sampling",
                        McpIncomingKind::Form => "form",
                        McpIncomingKind::Url => "url",
                        McpIncomingKind::Roots => "roots",
                    }
                    .into(),
                ),
            ),
        ];
        if let Some(id) = url_id {
            fields.push(("url_interaction_id", Value::Text(id.to_string())));
        }
        let params = JsonDocument::from_value(
            &Value::Map(
                Map::try_from_entries(
                    fields
                        .into_iter()
                        .map(|(key, value)| (key.into(), value))
                        .collect::<Vec<_>>(),
                )
                .map_err(FailureCode::McpProtocol.redact())?,
            ),
            &self.limits,
        )
        .map_err(FailureCode::McpProtocol.redact())?;
        let reserved = self.reserve(params.as_bytes().len())?;
        self.events
            .try_send(("htlk/interaction".into(), params, None, reserved))
            .map_err(FailureCode::Budget.redact())
    }
}
fn service_for(
    kind: McpIncomingKind,
    request: &JsonDocument,
) -> Result<McpClientService, RuntimeFailure> {
    let service = match kind {
        McpIncomingKind::Sampling => {
            protocol::sampling_service(as_map(get(as_map(request.value())?, "params")?)?)
        }
        McpIncomingKind::Form => McpClientService::ElicitationForm,
        McpIncomingKind::Url => McpClientService::ElicitationUrl,
        McpIncomingKind::Roots => McpClientService::Roots,
    };
    Ok(service)
}
