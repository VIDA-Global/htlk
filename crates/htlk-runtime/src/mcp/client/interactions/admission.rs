//! Bind raw callbacks to the current epoch and independently authorize their labels.
use super::*;
impl McpInteractionHost {
    pub(in crate::mcp::client) async fn receive(
        &self,
        source: Source<'_>,
        context: &McpInteractionContext,
        raw: Vec<u8>,
    ) -> Result<McpStoredInteraction, RuntimeFailure> {
        let Source {
            owner,
            server,
            session,
        } = source;
        let origin = context.origin.clone();
        let parent = context.parent_interaction;
        let deadline = context.deadline_ms;
        let labels = self.admit(owner, server, context, &raw)?;
        let now = self.persistence.clock.now_ms()?;
        if parent.is_some() {
            return self
                .persistence
                .store
                .receive_mcp_child_interaction(
                    owner,
                    session,
                    origin,
                    parent,
                    raw,
                    labels,
                    deadline,
                    now,
                    self.config.limits.requests_per_session,
                )
                .await
                .map_err(|e| fail(e.code()));
        }
        match owner.scope() {
            McpOwnerScope::Host(_) => {
                self.persistence
                    .store
                    .receive_mcp_interaction(
                        owner,
                        session,
                        raw,
                        labels,
                        deadline,
                        now,
                        self.config.limits.requests_per_session,
                    )
                    .await
            }
            McpOwnerScope::Run(_) => {
                self.persistence
                    .store
                    .receive_run_mcp_interaction(
                        owner,
                        session,
                        origin,
                        raw,
                        labels,
                        deadline,
                        now,
                        self.config.limits.requests_per_session,
                    )
                    .await
            }
        }
        .map_err(|e| fail(e.code()))
    }
    fn admit(
        &self,
        owner: &McpOwner,
        server: Digest,
        context: &McpInteractionContext,
        raw: &[u8],
    ) -> Result<SecurityLabels, RuntimeFailure> {
        let request =
            JsonDocument::new(raw, &self.limits).map_err(|_| fail(FailureCode::McpProtocol))?;
        validate_client_request(&request, &self.config, &self.limits)
            .map_err(|_| fail(FailureCode::McpProtocol))?;
        let labels = self
            .authorizer
            .request_labels(owner, server, &request)?
            .union(&context.labels, &self.limits)
            .map_err(|_| fail(FailureCode::Profile))?;
        self.authorizer.authorize(
            owner.host(),
            McpClientAuthorization {
                origin: context.origin.as_ref(),
                action: McpClientAction::Dispatch,
                owner,
                server: Some(server),
                interaction_id: None,
                request_digest: Some(request.digest()),
                labels: &labels,
                request: Some(&request),
                response: None,
            },
        )?;
        Ok(labels)
    }
}
