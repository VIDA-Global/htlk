//! Replay receipts before applying a new consent decision.
use super::*;

#[derive(Clone, Copy)]
pub(in super::super) struct Decision<'a> {
    pub id: Digest,
    pub request_digest: Digest,
    pub actor: &'a str,
    pub key: &'a str,
    pub result: &'a JsonDocument,
}

pub(in super::super) fn receipt(
    db: &Db,
    scope: Scope<'_>,
    decision: Decision<'_>,
    limits: &Limits,
) -> Result<Option<Digest>, StoreError> {
    let Decision {
        id,
        request_digest,
        actor,
        key,
        result,
    } = decision;
    let previous: Option<(String,String)> = db.query_row("SELECT url_id,result_digest FROM mcp_url_receipts WHERE owner_key=?1 AND principal=?2 AND idempotency_key=?3", params![scope.owner.key().to_string(), actor, key], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
    let Some(previous) = previous else {
        return Ok(None);
    };
    let old = inspect(db, scope, id, limits)?;
    if old.request.params().digest() != request_digest {
        return Err(StoreError::IdempotencyConflict);
    }
    let result_digest = hash_bytes(result.as_bytes());
    if previous != (id.to_string(), result_digest.to_string()) {
        return Err(StoreError::IdempotencyConflict);
    }
    let saved_digest: Option<String> = db.query_row(
        "SELECT result_digest FROM mcp_url_interactions WHERE url_id=?1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    if saved_digest != Some(result_digest.to_string()) {
        return Err(StoreError::Corrupt);
    }
    Ok(Some(result_digest))
}

pub(in super::super) fn respond(
    db: &Db,
    scope: Scope<'_>,
    decision: Decision<'_>,
    result_labels: &SecurityLabels,
    now: i64,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    let Decision {
        id,
        request_digest,
        actor,
        key,
        result,
    } = decision;
    bounded(result.as_bytes(), limits)?;
    let consent = McpUrlConsent::from_result(result).map_err(|_| StoreError::Invalid)?;
    let old = local_request(db, scope, id, request_digest, limits)?;
    let result_digest = hash_bytes(result.as_bytes());
    if let Some(saved) = receipt(db, scope, decision, limits)? {
        return Ok(saved);
    }
    let merged = approved_labels(&old, result_labels, now, limits)?;
    db.execute("UPDATE mcp_url_interactions SET consent=?2,result=?3,result_digest=?4,protection=?5 WHERE url_id=?1", params![id.to_string(), consent.as_str(), result.as_bytes(), result_digest.to_string(), protection(&merged, limits)?])?;
    db.execute(
        "INSERT INTO mcp_url_receipts VALUES(?1,?2,?3,?4,?5)",
        params![
            scope.owner.key().to_string(),
            actor,
            key,
            id.to_string(),
            result_digest.to_string()
        ],
    )?;
    Ok(result_digest)
}

fn local_request(
    db: &Db,
    scope: Scope<'_>,
    id: Digest,
    request_digest: Digest,
    limits: &Limits,
) -> Result<McpStoredUrlInteraction, StoreError> {
    let old = inspect(db, scope, id, limits)?;
    if old.callback_id.is_some() {
        return Err(StoreError::Invalid);
    }
    if old.request.params().digest() != request_digest {
        return Err(StoreError::IdempotencyConflict);
    }
    Ok(old)
}

fn approved_labels(
    old: &McpStoredUrlInteraction,
    result_labels: &SecurityLabels,
    now: i64,
    limits: &Limits,
) -> Result<SecurityLabels, StoreError> {
    if old.consent != McpUrlConsent::Pending {
        return Err(StoreError::IdempotencyConflict);
    }
    if now >= old.deadline_ms {
        return Err(StoreError::Deadline(crate::failure::FailureCode::Timeout));
    }
    let merged = old
        .labels
        .union(result_labels, limits)
        .map_err(|_| StoreError::Invalid)?;
    Ok(merged)
}
