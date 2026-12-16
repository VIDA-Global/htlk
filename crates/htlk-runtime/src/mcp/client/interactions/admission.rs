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
        let ingress = crate::store::McpInteractionIngress {
            session,
            request: raw,
            labels,
            deadline_ms: deadline,
            now_ms: now,
            maximum_records: self.config.limits.requests_per_session,
        };
        let store = &self.persistence.store;
        match (parent, owner.scope()) {
            (Some(_), _) => {
                store
                    .receive_mcp_child_interaction(owner, origin, parent, ingress)
                    .await
            }
            (None, McpOwnerScope::Host(_)) => store.receive_mcp_interaction(owner, ingress).await,
            (None, McpOwnerScope::Run(_)) => {
                store
                    .receive_run_mcp_interaction(owner, origin, ingress)
                    .await
            }
        }
        .map_err(RuntimeFailure::from_store)
    }
    fn admit(
        &self,
        owner: &McpOwner,
        server: Digest,
        context: &McpInteractionContext,
        raw: &[u8],
    ) -> Result<SecurityLabels, RuntimeFailure> {
        let request =
            JsonDocument::new(raw, &self.limits).map_err(FailureCode::McpProtocol.redact())?;
        validate_client_request(&request, &self.config, &self.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        let labels = self
            .authorizer
            .request_labels(owner, server, &request)?
            .union(&context.labels, &self.limits)
            .map_err(FailureCode::Profile.redact())?;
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
