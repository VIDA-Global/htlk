//! Correlate delivery with the recorded attempt, preferring an explicit decision.
use super::*;

pub(super) fn views(
    record: &StoredRecord,
    attempts: Vec<StoredRecord>,
    responses: &[StoredRecord],
    observations: &[StoredRecord],
) -> Result<Vec<AttemptView>, RuntimeError> {
    let mut attempts = attempts
        .into_iter()
        .map(|a| {
            let response = responses.iter().find(|r| r.key.id == a.key.id);
            let decision = observations
                .iter()
                .find(|r| r.key.id == format!("{}:decision", a.key.id));
            view(record, &a, response, decision)
        })
        .collect::<Result<Vec<_>, RuntimeError>>()?;
    attempts.sort_by_key(|a| a.number);
    Ok(attempts)
}

fn view(
    record: &StoredRecord,
    a: &StoredRecord,
    response: Option<&StoredRecord>,
    decision: Option<&StoredRecord>,
) -> Result<AttemptView, RuntimeError> {
    let (validation, delivery, failure_code) = result(record, a, response, decision)?;
    Ok(AttemptView {
        validation,
        delivery,
        failure_code,
        attempt_id: a.key.id.parse().map_err(RuntimeError::invariant)?,
        number: unsigned(&a.payload, "number")?,
        dispatch_state: string(&a.payload, "dispatch_state")?,
        method: string(&a.payload, "method")?,
        owner_fence: number(&a.payload, "owner_fence")?,
        timeout_ms: unsigned(&a.payload, "timeout_ms")?,
        policy_version: optional_text(&a.payload, "policy_version")?,
        replay_authorized: replay(&a.payload)?,
    })
}

type AttemptResult = (
    Option<String>,
    Option<crate::mcp::McpDelivery>,
    Option<FailureCode>,
);

fn result(
    record: &StoredRecord,
    a: &StoredRecord,
    response: Option<&StoredRecord>,
    decision: Option<&StoredRecord>,
) -> Result<AttemptResult, RuntimeError> {
    Ok((
        validation(record, a, decision)?,
        delivery(response)?,
        failure_code(decision.or(response))?,
    ))
}

fn validation(
    record: &StoredRecord,
    a: &StoredRecord,
    decision: Option<&StoredRecord>,
) -> Result<Option<String>, RuntimeError> {
    Ok(if let Some(decision) = decision {
        optional_text(&decision.payload, "decision")?
    } else if string(&record.payload, "status")? == "succeeded"
        && optional_text(&record.payload, "attempt_id")?.as_deref() == Some(a.key.id.as_str())
    {
        Some("accepted".into())
    } else {
        None
    })
}

fn replay(payload: &Value) -> Result<Option<bool>, RuntimeError> {
    Ok(match map(payload)?.get("replay_authorized") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(v)) => Some(*v),
        _ => return Err(err()),
    })
}

fn delivery(
    response: Option<&StoredRecord>,
) -> Result<Option<crate::mcp::McpDelivery>, RuntimeError> {
    response
        .map(|r| crate::mcp::McpDelivery::parse(&string(&r.payload, "delivery")?).ok_or_else(err))
        .transpose()
}

fn failure_code(record: Option<&StoredRecord>) -> Result<Option<FailureCode>, RuntimeError> {
    record
        .map(|r| optional_id(&r.payload, "failure_code"))
        .transpose()
        .map(Option::flatten)
}
