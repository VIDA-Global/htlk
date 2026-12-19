//! Freeze the provider request and verify retry-stable deduplication.
use super::*;

struct Prepared {
    method: String,
    params: Value,
    uri: Option<String>,
    encoded: JsonDocument,
    dedup: Value,
    protocol_key: Value,
}

impl Call<'_> {
    pub(super) async fn prepare(
        &self,
        settings: Settings,
        max_attempts: u64,
    ) -> Result<bool, RuntimeError> {
        crate::execution::processing::check()?;
        let Call {
            runtime,
            lease,
            record,
            binding,
            invocation,
            ..
        } = *self;
        require_result_policy(binding, &settings.policy)?;
        let number = next_number(record)?;
        if number > max_attempts {
            step::finish_failure(
                runtime,
                lease,
                record,
                FailureCode::McpTransport,
                labels(&record.payload, &runtime.config.limits)?,
            )
            .await?;
            return Ok(true);
        }
        let attempt = AttemptId::new(invocation, number, &runtime.config.limits)
            .map_err(RuntimeError::invariant)?;
        let prepared = self.freeze().await?;
        let payload = self.payload(number, &settings.effective, prepared)?;
        self.commit_prepared(attempt, number, payload).await
    }

    async fn commit_prepared(
        &self,
        attempt: AttemptId,
        number: u64,
        payload: Value,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime, lease, record, ..
        } = *self;
        let dedup = field(&payload, "deduplication")?.clone();
        let protocol_key = field(&payload, "protocol_key")?.clone();
        let payload_node = replace(
            &record.payload,
            [
                ("attempt_id", Value::Text(attempt.to_string())),
                ("attempt_number", Value::Integer(number as i64)),
                ("reason", Value::Text("prepared".into())),
                ("dispatch_deduplication", dedup),
                ("dispatch_protocol_key", protocol_key),
            ],
        )?;
        step::commit(
            runtime,
            lease,
            format!("prepare:{attempt}"),
            vec![
                insert(RecordFamily::Attempt, attempt, payload, false),
                update(record, payload_node, false),
            ],
            None,
        )
        .await?;
        Ok(true)
    }

    async fn freeze(&self) -> Result<Prepared, RuntimeError> {
        let Call {
            runtime,
            scope,
            binding,
            record,
            invocation,
            ..
        } = *self;
        let (method, params, uri) = request(runtime, scope, binding, record).await?;
        let encoded = JsonDocument::from_value(&params, &runtime.config.limits)
            .map_err(RuntimeError::invalid_input)?;
        let (dedup, protocol_key) = deduplication(runtime, binding, invocation, &params)?;
        let protocol_key = protocol_key.map_or(Value::Null, Value::Text);
        if let Some(previous) = map(&record.payload)?.get("dispatch_deduplication")
            && (previous != &dedup
                || field(&record.payload, "dispatch_protocol_key")? != &protocol_key)
        {
            return Err(RuntimeError::failure(FailureCode::Policy));
        }
        Ok(Prepared {
            method,
            params,
            uri,
            encoded,
            dedup,
            protocol_key,
        })
    }

    fn payload(
        &self,
        number: u64,
        effective: &ExecutionLimits,
        prepared: Prepared,
    ) -> Result<Value, RuntimeError> {
        let Prepared {
            method,
            params,
            uri,
            encoded,
            dedup,
            protocol_key,
        } = prepared;
        let Call {
            runtime,
            lease,
            invocation,
            binding,
            ..
        } = *self;
        let payload = object([
            ("dispatch_state", Value::Text("prepared".into())),
            ("invocation_id", Value::Text(invocation.to_string())),
            ("number", Value::Integer(number as i64)),
            ("method", Value::Text(method)),
            ("params", params),
            ("deduplication", dedup),
            ("protocol_key", protocol_key),
            ("encoded_request", Value::Bytes(encoded.as_bytes().to_vec())),
            ("requested_uri", uri.map_or(Value::Null, Value::Text)),
            (
                "result_policy",
                result_policy_value(binding, &runtime.config.limits)?,
            ),
            ("owner_fence", Value::Integer(lease.fence())),
            (
                "server_digest",
                Value::Text(
                    binding
                        .server()
                        .digest(&runtime.config.limits)
                        .map_err(RuntimeError::invariant)?
                        .to_string(),
                ),
            ),
            (
                "timeout_ms",
                Value::Integer(
                    i64::try_from(effective.attempt_timeout_ms().ok_or_else(err)?)
                        .map_err(RuntimeError::invariant)?,
                ),
            ),
        ])?;
        Ok(payload)
    }
}

fn next_number(record: &StoredRecord) -> Result<u64, RuntimeError> {
    let number = match map(&record.payload)?.get("attempt_number") {
        None | Some(Value::Null) => 1,
        Some(Value::Integer(n)) if *n > 0 => u64::try_from(*n)
            .map_err(RuntimeError::invariant)?
            .checked_add(1)
            .ok_or_else(err)?,
        _ => return Err(err()),
    };
    Ok(number)
}
