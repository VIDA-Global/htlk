//! Verify reconstructed requests, owner fences and durable response evidence.
use super::*;
use crate::execution::mcp;
use crate::mcp::McpDelivery;
use htlk_executable::McpBinding;
#[cfg(test)]
mod tests;

impl Recovery<'_> {
    pub(super) async fn attempts(&self) -> Result<(), RuntimeError> {
        let runtime = self.runtime;
        let lease = self.lease;
        for attempt in control::all(runtime, lease, RecordFamily::Attempt).await? {
            crate::execution::processing::check()?;
            self.check_attempt(&attempt).await?;
            dispatch(runtime, lease, &attempt).await?;
        }
        Ok(())
    }

    async fn check_attempt(&self, attempt: &StoredRecord) -> Result<(), RuntimeError> {
        let runtime = self.runtime;
        let (invocation, node) = self.invocation(attempt)?;
        let (_, executable, definition) = origins::resolve(&self.definitions, node)?;
        let binding = binding(executable, definition)?;
        let args = arguments(runtime, node).await?;
        let limits = &runtime.config.limits;
        request(attempt, binding, args, limits)?;
        authority(attempt, node, binding, self.fence, limits)?;
        identity(attempt, invocation, limits)?;
        protocol(attempt, node, limits)
    }
}

fn binding<'a>(
    executable: &'a Executable,
    definition: &Node,
) -> Result<&'a McpBinding, RuntimeError> {
    let Operation::Mcp { binding, .. } = definition.fields().operation else {
        return Err(corrupt());
    };
    let binding = executable
        .document()
        .fields()
        .bindings
        .get(&binding)
        .ok_or_else(corrupt)?;
    Ok(binding)
}

async fn arguments(runtime: &Runtime, node: &StoredRecord) -> Result<Value, RuntimeError> {
    let args = if let Some(value) = map(field(&node.payload, "inputs")?)?.get("arguments") {
        let id = entry(value)?.ok_or_else(corrupt)?;
        let metadata = runtime.store.artifact_metadata(id).await?;
        let bytes = runtime
            .store
            .artifact_bytes(id, metadata.storage_reference())
            .await?;
        metadata.verify_value(&bytes, &runtime.config.limits)?
    } else {
        object([])?
    };
    Ok(args)
}

fn request(
    attempt: &StoredRecord,
    binding: &McpBinding,
    args: Value,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let (method, params, uri) = mcp::encode_request(binding, args, limits)?;
    if string(&attempt.payload, "method")? != method
        || *field(&attempt.payload, "params")? != params
        || *field(&attempt.payload, "requested_uri")? != uri.map_or(Value::Null, Value::Text)
    {
        return Err(corrupt());
    }
    Ok(())
}

fn authority(
    attempt: &StoredRecord,
    node: &StoredRecord,
    binding: &McpBinding,
    fence: i64,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let effective = ExecutionLimits::from_value(field(&node.payload, "effective_limits")?, limits)
        .map_err(RuntimeError::corrupt)?;
    let timeout = number(&attempt.payload, "timeout_ms")?;
    let owner = number(&attempt.payload, "owner_fence")?;
    if digest(&attempt.payload, "server_digest")?
        != binding
            .server()
            .digest(limits)
            .map_err(RuntimeError::corrupt)?
    {
        return Err(corrupt());
    }
    check_limits(timeout, owner, fence, &effective)
}

fn check_limits(
    timeout: i64,
    owner: i64,
    fence: i64,
    effective: &ExecutionLimits,
) -> Result<(), RuntimeError> {
    if timeout <= 0
        || timeout as u64 > effective.attempt_timeout_ms().ok_or_else(corrupt)?
        || owner <= 0
        || owner > fence
    {
        return Err(corrupt());
    }
    Ok(())
}

fn identity(
    attempt: &StoredRecord,
    invocation: InvocationId,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let number = number(&attempt.payload, "number")?;
    let id = AttemptId::new(
        invocation,
        u64::try_from(number).map_err(RuntimeError::corrupt)?,
        limits,
    )
    .map_err(RuntimeError::corrupt)?;
    if id.to_string() != attempt.key.id {
        return Err(corrupt());
    }
    Ok(())
}

fn protocol(
    attempt: &StoredRecord,
    node: &StoredRecord,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    if field(&attempt.payload, "deduplication")? != field(&node.payload, "dispatch_deduplication")?
        || field(&attempt.payload, "protocol_key")?
            != field(&node.payload, "dispatch_protocol_key")?
    {
        return Err(corrupt());
    }
    encoding(attempt, limits)
}

fn encoding(attempt: &StoredRecord, limits: &Limits) -> Result<(), RuntimeError> {
    let Value::Bytes(encoded) = field(&attempt.payload, "encoded_request")? else {
        return Err(corrupt());
    };
    if JsonDocument::from_value(field(&attempt.payload, "params")?, limits)
        .map_err(RuntimeError::corrupt)?
        .as_bytes()
        != encoded
    {
        return Err(corrupt());
    }
    Ok(())
}

async fn dispatch(
    runtime: &Runtime,
    lease: &RunLease,
    attempt: &StoredRecord,
) -> Result<(), RuntimeError> {
    match string(&attempt.payload, "dispatch_state")?.as_str() {
        "prepared" | "possibly_sent" if !attempt.final_record => {},
        "response_recorded" if attempt.final_record => {
            let response = runtime
                .store
                .record(
                    lease.run_id(),
                    &key(RecordFamily::Response, &attempt.key.id),
                )
                .await?;
            check_response(&response, &runtime.config.limits)?;
        },
        _ => return Err(corrupt()),
    }
    Ok(())
}

fn check_response(response: &StoredRecord, limits: &Limits) -> Result<(), RuntimeError> {
    if !response.final_record {
        return Err(corrupt());
    }
    labels(&response.payload, limits)?;
    mcp::protocol_error(&response.payload, limits)?;
    let delivery =
        McpDelivery::parse(&string(&response.payload, "delivery")?).ok_or_else(corrupt)?;
    evidence(response, delivery)
}

fn evidence(response: &StoredRecord, delivery: McpDelivery) -> Result<(), RuntimeError> {
    let fields = map(&response.payload)?;
    if let Some(raw) = fields.get("raw") {
        let Value::Bytes(raw) = raw else {
            return Err(corrupt());
        };
        if delivery != McpDelivery::ResponseReceived
            || digest(&response.payload, "raw_digest")? != htlk_executable::digest::hash_bytes(raw)
            || fields.get("failure_code").is_some()
            || fields.get("observed_failure_code").is_some()
        {
            return Err(corrupt());
        }
    } else {
        failures(response, delivery)?;
    }
    Ok(())
}

fn failures(response: &StoredRecord, delivery: McpDelivery) -> Result<(), RuntimeError> {
    let fields = map(&response.payload)?;
    if fields.get("raw_digest").is_some() {
        return Err(corrupt());
    }
    let saved = string(&response.payload, "failure_code")?
        .parse::<FailureCode>()
        .map_err(RuntimeError::corrupt)?;
    if let Some(code) = fields.get("observed_failure_code") {
        let Value::Text(code) = code else {
            return Err(corrupt());
        };
        let observed = code.parse::<FailureCode>().map_err(RuntimeError::corrupt)?;
        // Only an uncertain send can mask the observed failure for replay safety.
        if saved != observed
            && !(delivery == McpDelivery::PossiblySent && saved == FailureCode::EffectUncertain)
        {
            return Err(corrupt());
        }
    }
    Ok(())
}
