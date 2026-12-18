//! Preserve rejected or late service evidence separately from the selected reply.
use super::*;
use crate::store::{McpLateEvidence, McpReplySubmission};

impl McpInteractionHost {
    pub(in crate::mcp::client) async fn finish(
        &self,
        owner: &McpOwner,
        record: &McpStoredInteraction,
        mut outcome: McpServiceOutcome,
    ) -> Result<McpStoredInteraction, RuntimeFailure> {
        let request = JsonDocument::new(&record.request, &self.limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        let rejected = self.check_outcome(owner, &request, &mut outcome)?;
        let reply = response(&request, outcome.result.as_ref(), &self.limits)?;
        let usage = outcome
            .usage
            .map(|usage| usage.to_value(&self.limits))
            .transpose()?;
        let retention = 16.min(self.persistence.store.config().max_page_size);
        if let Some(rejected) = rejected {
            let _ = self
                .persistence
                .store
                .retain_mcp_late_reply(
                    owner,
                    record.id,
                    McpLateEvidence {
                        reply: rejected,
                        labels: outcome.labels.clone(),
                        work_delivery: outcome.delivery,
                        usage: usage.clone(),
                    },
                    retention,
                )
                .await;
        }
        let saved = self
            .persistence
            .store
            .complete_mcp_work(
                owner,
                record.id,
                McpReplySubmission {
                    responder: owner.host(),
                    idempotency_key: &format!("host-handler:{}", record.id),
                    reply: reply.clone(),
                    labels: outcome.labels.clone(),
                    now_ms: self.persistence.clock.now_ms()?,
                },
                usage.clone(),
                outcome.delivery,
            )
            .await;
        match saved {
            Ok(record) => Ok(record),
            Err(error) => {
                let _ = self
                    .persistence
                    .store
                    .retain_mcp_late_reply(
                        owner,
                        record.id,
                        McpLateEvidence {
                            reply,
                            labels: outcome.labels,
                            work_delivery: outcome.delivery,
                            usage,
                        },
                        retention,
                    )
                    .await;
                Err(fail(error.code()))
            },
        }
    }

    fn check_outcome(
        &self,
        owner: &McpOwner,
        request: &JsonDocument,
        outcome: &mut McpServiceOutcome,
    ) -> Result<Option<Vec<u8>>, RuntimeFailure> {
        let result_document = match &outcome.result {
            Ok(result) => result,
            Err(error) => error.document(),
        };
        outcome.labels = outcome
            .labels
            .union(
                &self
                    .authorizer
                    .result_labels(owner.host(), owner, result_document)?,
                &self.limits,
            )
            .map_err(FailureCode::Profile.redact())?;
        let rejected = if let Ok(result) = &outcome.result
            && (outcome.delivery != McpWorkDelivery::Completed
                || validate_client_result(request, result, &self.config, &self.limits).is_err())
        {
            let rejected = response(request, Ok(result), &self.limits).ok();
            outcome.result = Err(rpc_error(
                -32603,
                "Invalid host-service result.",
                &self.limits,
            )?);
            rejected
        } else {
            None
        };
        Ok(rejected)
    }
}
