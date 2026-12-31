//! Persist provider responses before acceptance and retain late evidence.
use super::*;
use crate::records::SecurityLabels;
#[cfg(test)]
mod tests;

pub(super) struct OutcomeWriter<'a> {
    pub runtime: &'a Runtime,
    pub lease: &'a RunLease,
    pub attempt: &'a StoredRecord,
}

impl OutcomeWriter<'_> {
    pub(super) async fn record(
        &self,
        outcome: McpOutcome,
        protocol_error: Option<crate::mcp::client::McpRpcError>,
        policy: &McpPolicy,
        influence: SecurityLabels,
        deadline: Option<i64>,
    ) -> Result<bool, RuntimeError> {
        let Self { runtime, lease, attempt } = *self;
        let attempt_id = &attempt.key.id;
        // A ready reply can win the executor's race with its timeout, including
        // a response sent by a peer during cancellation grace.
        let late = outcome.delivery == McpDelivery::ResponseReceived
            && matches!(deadline,Some(end) if runtime.clock.now_ms()? >= end);
        let mut response = response_payload(runtime, outcome, protocol_error, policy.replay_safe)?;
        let response_labels = self.response_labels(influence, policy).await?;
        if late {
            runtime
                .store
                .save_late_response(lease.run_id(), attempt_id, &response, &response_labels)
                .await?;
            response = response_payload(
                runtime,
                McpOutcome {
                    delivery: McpDelivery::PossiblySent,
                    result: Err(crate::failure::RuntimeFailure::new(FailureCode::McpTimeout)),
                },
                None,
                policy.replay_safe,
            )?;
        }
        let response = replace(
            &response,
            [(
                "influence_labels",
                response_labels.to_value(&runtime.config.limits)?,
            )],
        )?;
        self.persist(response, response_labels).await
    }

    async fn response_labels(
        &self,
        influence: SecurityLabels,
        policy: &McpPolicy,
    ) -> Result<SecurityLabels, RuntimeError> {
        let id = self
            .attempt
            .key
            .id
            .parse()
            .map_err(RuntimeError::invariant)?;
        let (_, client_labels) = self
            .runtime
            .store
            .run_client_metadata(self.lease.run_id(), None, Some(id))
            .await?;
        let limits = &self.runtime.config.limits;
        Ok(influence
            .union(&policy.result_labels, limits)?
            .union(&client_labels, limits)?)
    }

    async fn persist(
        &self,
        response: Value,
        response_labels: SecurityLabels,
    ) -> Result<bool, RuntimeError> {
        let Self { runtime, lease, attempt } = *self;
        let attempt_id = &attempt.key.id;
        let current = runtime.store.record(lease.run_id(), &attempt.key).await?;
        // Discovery may have closed the session before a lease renewal advanced
        // the scheduler sequence. Preserve its failure rather than reconnecting
        // to a closed session. The transaction still fences the lease and CASes
        // the unchanged attempt; dispatch already invalidates its own snapshot.
        if current == *attempt {
            crate::execution::working::with(|set| set.reset(0));
        }
        match self.commit_evidence(&current, response.clone()).await {
            Ok(()) => {},
            Err(RuntimeError::Storage(
                crate::store::StoreError::Terminal | crate::store::StoreError::Fenced,
            )) => {
                runtime
                    .store
                    .save_late_response(lease.run_id(), attempt_id, &response, &response_labels)
                    .await?;
            },
            Err(error) => return Err(error),
        }
        Ok(true)
    }

    // The only worker publication allowed after processing expiry. Construct
    // the two evidence writes here; never accept arbitrary transitions, new
    // attempts, artifact bytes, graph progress or a terminal status.
    async fn commit_evidence(
        &self,
        current: &StoredRecord,
        response: Value,
    ) -> Result<(), RuntimeError> {
        use crate::store::{Transition, TransitionContext};
        let Self { runtime, lease, .. } = *self;
        let transition = Transition {
            context: TransitionContext {
                command_id: format!("response:{}", current.key.id),
                actor: lease.owner().into(),
                causation: "execution".into(),
                timestamp_ms: runtime.clock.now_ms()?,
            },
            writes: response_writes(current, response, false)?,
            next_status: None,
            root: None,
            expected_fingerprint: None,
        };
        let sequence = crate::execution::working::with(|set| set.sequence).filter(|s| *s > 0);
        let receipt = runtime
            .store
            .commit_with_artifacts(lease, transition, sequence, Vec::new())
            .await?;
        // These two writes affect only attempt and response. Reuse the
        // projection only when the receipt immediately follows dispatch.
        crate::execution::working::install(|set| {
            set.committed(receipt.sequence, Vec::new(), &runtime.config.limits)
        });
        Ok(())
    }
}

pub(super) fn response_payload(
    runtime: &Runtime,
    outcome: McpOutcome,
    protocol_error: Option<crate::mcp::client::McpRpcError>,
    replay_safe: bool,
) -> Result<Value, RuntimeError> {
    encode_response(
        &runtime.config.limits,
        response_limit(runtime),
        outcome,
        protocol_error,
        replay_safe,
    )
}

fn encode_response(
    limits: &htlk_executable::cbor::Limits,
    maximum: usize,
    mut outcome: McpOutcome,
    protocol_error: Option<crate::mcp::client::McpRpcError>,
    replay_safe: bool,
) -> Result<Value, RuntimeError> {
    let delivery = outcome.delivery;
    let protocol_error = protocol_error.filter(|error| {
        let valid = valid_error(limits, maximum, &outcome, error);
        if !valid {
            outcome.result = Err(crate::failure::RuntimeFailure::new(
                FailureCode::McpProtocol,
            ));
        }
        valid
    });
    let response = encode_outcome(maximum, outcome, replay_safe)?;
    let response = if let Some(error) = protocol_error {
        replace(
            &response,
            [
                ("protocol_error", Value::Bytes(error.as_bytes().to_vec())),
                (
                    "protocol_error_digest",
                    Value::Text(htlk_executable::digest::hash_bytes(error.as_bytes()).to_string()),
                ),
            ],
        )?
    } else {
        response
    };
    replace(
        &response,
        [("delivery", Value::Text(delivery.as_str().into()))],
    )
}

fn encode_outcome(
    maximum: usize,
    outcome: McpOutcome,
    replay_safe: bool,
) -> Result<Value, RuntimeError> {
    let delivery = outcome.delivery;
    match outcome.result {
        Ok(raw) if delivery == McpDelivery::ResponseReceived && raw.len() <= maximum => object([
            (
                "raw_digest",
                Value::Text(htlk_executable::digest::hash_bytes(&raw).to_string()),
            ),
            ("raw", Value::Bytes(raw)),
        ]),
        Ok(_) => failed(delivery, replay_safe, FailureCode::McpProtocol),
        Err(error) => failed(delivery, replay_safe, error.code()),
    }
}

fn valid_error(
    limits: &htlk_executable::cbor::Limits,
    maximum: usize,
    outcome: &McpOutcome,
    error: &crate::mcp::client::McpRpcError,
) -> bool {
    outcome.delivery == McpDelivery::ResponseReceived
        && outcome.result.is_err()
        && error.as_bytes().len() <= maximum
        && JsonDocument::new(error.as_bytes(), limits).is_ok()
}

fn failed(
    delivery: McpDelivery,
    replay_safe: bool,
    observed: FailureCode,
) -> Result<Value, RuntimeError> {
    let code = if delivery == McpDelivery::PossiblySent && !replay_safe {
        FailureCode::EffectUncertain
    } else {
        observed
    };
    object([
        ("failure_code", Value::Text(code.to_string())),
        ("observed_failure_code", Value::Text(observed.to_string())),
    ])
}

pub(super) fn response_writes(
    attempt: &StoredRecord,
    response: Value,
    recovered: bool,
) -> Result<Vec<crate::store::RecordWrite>, RuntimeError> {
    let mut payload = replace(
        &attempt.payload,
        [("dispatch_state", Value::Text("response_recorded".into()))],
    )?;
    if recovered {
        payload = replace(&payload, [("host_recovered", Value::Bool(true))])?;
    }
    Ok(vec![
        update(attempt, payload, true),
        insert(RecordFamily::Response, &attempt.key.id, response, true),
    ])
}

pub(in crate::execution) fn protocol_error<'a>(
    response: &'a Value,
    limits: &htlk_executable::cbor::Limits,
) -> Result<Option<&'a [u8]>, RuntimeError> {
    let fields = map(response)?;
    let invalid = || RuntimeError::failure(FailureCode::Digest);
    let Some(raw) = fields.get("protocol_error") else {
        if fields.get("protocol_error_digest").is_some() {
            return Err(invalid());
        }
        return Ok(None);
    };
    let Value::Bytes(raw) = raw else {
        return Err(invalid());
    };
    if fields.get("raw").is_some() || fields.get("failure_code").is_none() {
        return Err(invalid());
    }
    verify_error(response, raw, limits)?;
    Ok(Some(raw))
}

fn verify_error(
    response: &Value,
    raw: &[u8],
    limits: &htlk_executable::cbor::Limits,
) -> Result<(), RuntimeError> {
    let invalid = || RuntimeError::failure(FailureCode::Digest);
    if string(response, "delivery")? != McpDelivery::ResponseReceived.as_str()
        || raw.len() > limits.max_document_bytes / 8
        || digest(response, "protocol_error_digest")? != htlk_executable::digest::hash_bytes(raw)
    {
        return Err(invalid());
    }
    let document = JsonDocument::new(raw, limits).map_err(|_| invalid())?;
    crate::mcp::client::McpRpcError::new(document).map_err(|_| invalid())?;
    Ok(())
}
