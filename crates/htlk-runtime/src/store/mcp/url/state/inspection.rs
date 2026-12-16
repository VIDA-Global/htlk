//! A callback reply, when present, is the only authoritative source of callback consent.
use super::rusqlite::Row;
use super::*;
use htlk_executable::cbor::Map;
pub(in super::super) fn inspect(
    db: &Db,
    scope: Scope<'_>,
    id: Digest,
    limits: &Limits,
) -> Result<McpStoredUrlInteraction, StoreError> {
    let mut statement = db.prepare("SELECT u.callback_id,u.params,u.params_digest,u.protection,u.deadline_ms,u.consent,u.result,u.result_digest,u.completed_ms,e.closed,u.origin FROM mcp_url_interactions u JOIN mcp_epochs e ON e.session_id=u.session_id WHERE u.url_id=?1 AND u.owner_key=?2 AND u.server_digest=?3 AND u.session_id=?4 AND e.server_digest=u.server_digest AND e.owner_key=u.owner_key")?;
    let mut rows = statement.query(params![
        id.to_string(),
        scope.owner.key().to_string(),
        scope.server.to_string(),
        scope.session.to_string()
    ])?;
    let row = rows.next()?.ok_or(StoreError::Missing)?;
    let mut stored = decode(row, scope, id, limits)?;
    if let Some(callback) = stored.callback_id {
        apply_callback(db, scope, callback, &mut stored, limits)?;
    }
    Ok(stored)
}
fn decode(
    row: &Row<'_>,
    scope: Scope<'_>,
    id: Digest,
    limits: &Limits,
) -> Result<McpStoredUrlInteraction, StoreError> {
    let request = request(row, scope, id, limits)?;
    let labels = labels(&required_blob(row, 3, limits)?, limits)?;
    let consent = consent(row, limits)?;
    let callback_id = callback_id(row)?;
    let origin = stored_origin(row, 10, limits)?;
    Ok(McpStoredUrlInteraction {
        origin,
        id,
        server: scope.server,
        session: scope.session,
        callback_id,
        request,
        labels,
        consent,
        completed_ms: row.get(8)?,
        deadline_ms: row.get(4)?,
        session_closed: row.get(9)?,
    })
}
fn callback_id(row: &Row<'_>) -> Result<Option<Digest>, StoreError> {
    let callback_id: Option<Digest> = row
        .get::<_, Option<String>>(0)?
        .map(|id| id.parse().map_err(|_| StoreError::Corrupt))
        .transpose()?;
    Ok(callback_id)
}
fn request(
    row: &Row<'_>,
    scope: Scope<'_>,
    id: Digest,
    limits: &Limits,
) -> Result<McpUrlRequest, StoreError> {
    let params = blob(row, 1, limits)?.ok_or(StoreError::Corrupt)?;
    let params = JsonDocument::new(&params, limits).map_err(|_| StoreError::Corrupt)?;
    let request =
        McpUrlRequest::from_params(params.value(), limits).map_err(|_| StoreError::Corrupt)?;
    if request.params().digest().to_string() != row.get::<_, String>(2)?
        || url_id(scope, request.elicitation_id(), limits)? != id
    {
        return Err(StoreError::Corrupt);
    }
    Ok(request)
}
fn consent(row: &Row<'_>, limits: &Limits) -> Result<McpUrlConsent, StoreError> {
    let consent = McpUrlConsent::parse(&row.get::<_, String>(5)?).ok_or(StoreError::Corrupt)?;
    let result = blob(row, 6, limits)?;
    let result_digest: Option<String> = row.get(7)?;
    if let Some(result) = result {
        check_result(result, result_digest, consent, limits)?;
    } else if result_digest.is_some() || consent != McpUrlConsent::Pending {
        return Err(StoreError::Corrupt);
    }
    Ok(consent)
}
fn check_result(
    result: Vec<u8>,
    result_digest: Option<String>,
    consent: McpUrlConsent,
    limits: &Limits,
) -> Result<(), StoreError> {
    bounded(&result, limits).map_err(|_| StoreError::Corrupt)?;
    if Some(hash_bytes(&result).to_string()) != result_digest
        || McpUrlConsent::from_result(
            &JsonDocument::new(&result, limits).map_err(|_| StoreError::Corrupt)?,
        )
        .map_err(|_| StoreError::Corrupt)?
            != consent
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
fn apply_callback(
    db: &Db,
    scope: Scope<'_>,
    callback: Digest,
    stored: &mut McpStoredUrlInteraction,
    limits: &Limits,
) -> Result<(), StoreError> {
    let mut statement = db.prepare("SELECT reply,protection,reply_digest,request,request_digest,raw_digest,origin_run,origin_invocation,origin_attempt FROM mcp_interactions WHERE interaction_id=?1 AND owner_key=?2 AND session_id=?3")?;
    let mut callbacks = statement.query(params![
        callback.to_string(),
        scope.owner.key().to_string(),
        scope.session.to_string()
    ])?;
    let callback = callbacks.next()?.ok_or(StoreError::Corrupt)?;
    if callback_origin(callback, limits)? != stored.origin {
        return Err(StoreError::Corrupt);
    }
    apply_evidence(callback, stored, limits)
}
fn callback_origin(
    callback: &Row<'_>,
    limits: &Limits,
) -> Result<Option<McpOperationOrigin>, StoreError> {
    let callback_origin = match (
        callback.get::<_, Option<String>>(6)?,
        callback.get::<_, Option<String>>(7)?,
        callback.get::<_, Option<String>>(8)?,
    ) {
        (None, None, None) => None,
        (Some(run), Some(invocation), Some(attempt)) => Some(McpOperationOrigin {
            run_id: crate::identity::RunId::new(run, limits).map_err(|_| StoreError::Corrupt)?,
            invocation_id: invocation.parse().map_err(|_| StoreError::Corrupt)?,
            attempt_id: attempt.parse().map_err(|_| StoreError::Corrupt)?,
        }),
        _ => return Err(StoreError::Corrupt),
    };
    Ok(callback_origin)
}
fn apply_evidence(
    callback: &Row<'_>,
    stored: &mut McpStoredUrlInteraction,
    limits: &Limits,
) -> Result<(), StoreError> {
    let reply = blob(callback, 0, limits)?;
    let protection = required_blob(callback, 1, limits)?;
    let original = original(callback, limits)?;
    let fields = check_params(&original, &stored.request, limits)?;
    stored.labels = merge_labels(&stored.labels, &protection, limits)?;
    if let Some(reply) = reply {
        stored.consent = resolve(callback, reply, fields, stored.consent, limits)?;
    } else if callback.get::<_, Option<String>>(2)?.is_some() {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
fn merge_labels(
    current: &SecurityLabels,
    protection: &[u8],
    limits: &Limits,
) -> Result<SecurityLabels, StoreError> {
    current
        .union(&labels(protection, limits)?, limits)
        .map_err(|_| StoreError::Corrupt)
}
fn original(callback: &Row<'_>, limits: &Limits) -> Result<JsonDocument, StoreError> {
    let original = blob(callback, 3, limits)?.ok_or(StoreError::Corrupt)?;
    if hash_bytes(&original).to_string() != callback.get::<_, String>(5)? {
        return Err(StoreError::Corrupt);
    }
    let original = JsonDocument::new(&original, limits).map_err(|_| StoreError::Corrupt)?;
    if original.digest().to_string() != callback.get::<_, String>(4)? {
        return Err(StoreError::Corrupt);
    }
    Ok(original)
}
fn check_params<'a>(
    original: &'a JsonDocument,
    request: &McpUrlRequest,
    limits: &Limits,
) -> Result<&'a Map, StoreError> {
    let Value::Map(original) = original.value() else {
        return Err(StoreError::Corrupt);
    };
    if original.get("method") != Some(&Value::Text("elicitation/create".into())) {
        return Err(StoreError::Corrupt);
    }
    let original_params =
        McpUrlRequest::from_params(original.get("params").ok_or(StoreError::Corrupt)?, limits)
            .map_err(|_| StoreError::Corrupt)?;
    if original_params.params().digest() != request.params().digest() {
        return Err(StoreError::Corrupt);
    }
    Ok(original)
}
fn resolve(
    callback: &Row<'_>,
    reply: Vec<u8>,
    original: &Map,
    mut consent: McpUrlConsent,
    limits: &Limits,
) -> Result<McpUrlConsent, StoreError> {
    if Some(hash_bytes(&reply).to_string()) != callback.get::<_, Option<String>>(2)? {
        return Err(StoreError::Corrupt);
    }
    let reply = JsonDocument::new(&reply, limits).map_err(|_| StoreError::Corrupt)?;
    let Value::Map(fields) = reply.value() else {
        return Err(StoreError::Corrupt);
    };
    check_envelope(fields, original)?;
    if let Some(result) = fields.get("result") {
        let observed = McpUrlConsent::from_result(
            &JsonDocument::from_value(result, limits).map_err(|_| StoreError::Corrupt)?,
        )
        .map_err(|_| StoreError::Corrupt)?;
        if consent != McpUrlConsent::Pending && consent != observed {
            return Err(StoreError::Corrupt);
        }
        consent = observed;
    }
    Ok(consent)
}
fn check_envelope(fields: &Map, original: &Map) -> Result<(), StoreError> {
    if fields.get("jsonrpc") != Some(&Value::Text("2.0".into()))
        || fields.get("id") != original.get("id")
        || fields.get("method").is_some()
        || fields.get("result").is_some() == fields.get("error").is_some()
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
