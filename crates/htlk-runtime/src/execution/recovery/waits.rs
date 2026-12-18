//! Verify wait ownership, generation and accepted response commitments.
use super::*;
#[cfg(all(test, feature = "sqlite"))]
mod tests;

impl Recovery<'_> {
    pub(super) async fn waits(&self) -> Result<(), RuntimeError> {
        let runtime = self.runtime;
        let lease = self.lease;
        for wait in control::all(runtime, lease, RecordFamily::Wait).await? {
            let (invocation, node) = self.invocation(&wait)?;
            let generation = number(&wait.payload, "generation")?;
            let purpose = self.purpose(&wait, node)?;
            let limits = &runtime.config.limits;
            identity(&wait, node, invocation, generation, &purpose, limits)?;
            evidence(&wait, node, invocation, &purpose, limits)?;
        }
        Ok(())
    }

    fn purpose(&self, wait: &StoredRecord, node: &StoredRecord) -> Result<String, RuntimeError> {
        let (scope, _, definition) = origins::resolve(&self.definitions, node)?;
        let purpose = string(&wait.payload, "purpose")?;
        let limits = &self.runtime.config.limits;
        match purpose.as_str() {
            "input" => input(wait, definition, &self.scopes, scope, limits)?,
            "approval" if matches!(definition.fields().operation, Operation::Mcp { .. }) => {},
            _ => return Err(corrupt()),
        }
        Ok(purpose)
    }
}

fn evidence(
    wait: &StoredRecord,
    node: &StoredRecord,
    invocation: InvocationId,
    purpose: &str,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let state = state(wait)?;
    if purpose == "input" && state == "accepted" {
        reply(wait, limits)?;
    }
    if purpose == "approval" {
        approval(wait, node, invocation, limits)?;
    }
    labels(&wait.payload, limits)?;
    Ok(())
}

fn input(
    wait: &StoredRecord,
    definition: &Node,
    scopes: &[StoredRecord],
    scope: ScopeInstanceId,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let Operation::Wait { topic, .. } = &definition.fields().operation else {
        return Err(corrupt());
    };
    let ty = htlk_executable::ValueType::from_value(
        field(&wait.payload, "response_type")?,
        htlk_executable::TypeContext::Value,
        limits,
    )
    .map_err(RuntimeError::corrupt)?;
    let policy = field(&wait.payload, "authorization_policy")?;
    let owner = scopes
        .iter()
        .find(|s| s.key.id == scope.to_string())
        .ok_or_else(corrupt)?;
    contract(wait, definition, topic, &ty)?;
    authorization(policy, owner)
}

fn contract(
    wait: &StoredRecord,
    definition: &Node,
    topic: &str,
    ty: &htlk_executable::ValueType,
) -> Result<(), RuntimeError> {
    if string(&wait.payload, "topic")? != topic
        || definition
            .fields()
            .outputs
            .get("value")
            .ok_or_else(corrupt)?
            .value_type()
            != ty
    {
        return Err(corrupt());
    }
    Ok(())
}

fn authorization(policy: &Value, owner: &StoredRecord) -> Result<(), RuntimeError> {
    if string(policy, "authority")?.is_empty()
        || string(policy, "version")?.is_empty()
        || field(policy, "requester")? != field(&owner.payload, "principal")?
    {
        return Err(corrupt());
    }
    Ok(())
}

fn identity(
    wait: &StoredRecord,
    node: &StoredRecord,
    invocation: InvocationId,
    generation: i64,
    purpose: &str,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let expected = match purpose {
        "input" if generation == 0 => WaitId::input(invocation, limits),
        "approval" => WaitId::approval(
            invocation,
            u64::try_from(generation).map_err(RuntimeError::corrupt)?,
            limits,
        ),
        _ => return Err(corrupt()),
    }
    .map_err(RuntimeError::corrupt)?;
    if expected.to_string() != wait.key.id
        || number(&wait.payload, "expires_at")? > number(&node.payload, "deadline_ms")?
    {
        return Err(corrupt());
    }
    Ok(())
}

fn state(wait: &StoredRecord) -> Result<String, RuntimeError> {
    let state = string(&wait.payload, "state")?;
    if !matches!(
        state.as_str(),
        "open" | "accepted" | "expired" | "cancelled"
    ) || wait.final_record != (state != "open")
    {
        return Err(corrupt());
    }
    Ok(state)
}

fn reply(wait: &StoredRecord, limits: &Limits) -> Result<(), RuntimeError> {
    let Value::Bytes(raw) = field(&wait.payload, "reply_value")? else {
        return Err(corrupt());
    };
    let value = htlk_executable::cbor::decode(raw, limits).map_err(RuntimeError::corrupt)?;
    let ty = htlk_executable::ValueType::from_value(
        field(&wait.payload, "response_type")?,
        htlk_executable::TypeContext::Value,
        limits,
    )
    .map_err(RuntimeError::corrupt)?;
    let digest =
        crate::identity::ValueDigest::new(&ty, &value, limits).map_err(RuntimeError::corrupt)?;
    if string(&wait.payload, "accepted_reply_digest")? != digest.to_string() {
        return Err(corrupt());
    }
    Ok(())
}

fn approval(
    wait: &StoredRecord,
    node: &StoredRecord,
    invocation: InvocationId,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let request = field(&wait.payload, "approval_request")?;
    let digest = crate::identity::hash("approval_request", &[request], limits)
        .map_err(RuntimeError::corrupt)?;
    if string(&wait.payload, "request_digest")? != digest.to_string()
        || field(request, "input_hash")? != field(&node.payload, "input_hash")?
        || string(request, "invocation_id")? != invocation.to_string()
    {
        return Err(corrupt());
    }
    Ok(())
}
