//! Check the exact RPC failure and its ordered, complete URL link set.
use super::*;

pub(in super::super) fn original_error(
    db: &Db,
    scope: Scope<'_>,
    rpc: &McpRequestId,
    limits: &Limits,
) -> Result<McpStoredUrlRequiredError, StoreError> {
    let id = error_id(scope, rpc, limits)?;
    let mut statement = db.prepare("SELECT request_id,error,error_digest,protection,origin FROM mcp_url_required_errors WHERE error_id=?1")?;
    let mut errors = statement.query([id.to_string()])?;
    let row = errors.next()?.ok_or(StoreError::Missing)?;
    let Evidence {
        request_id,
        error,
        raw_digest,
        protection,
        origin,
    } = read(row, limits)?;
    let error = validate(rpc, &request_id, &error, raw_digest, limits)?;
    let interactions = links(db, scope, id, &error, limits)?;
    Ok(McpStoredUrlRequiredError {
        origin,
        request_id: rpc.clone(),
        error,
        labels: labels(&protection, limits)?,
        interactions,
    })
}

struct Evidence {
    request_id: Vec<u8>,
    error: Vec<u8>,
    raw_digest: String,
    protection: Vec<u8>,
    origin: Option<McpOperationOrigin>,
}

fn read(row: &rusqlite::Row<'_>, limits: &Limits) -> Result<Evidence, StoreError> {
    let request_id = required_blob(row, 0, limits)?;
    let error = required_blob(row, 1, limits)?;
    let raw_digest = row.get(2)?;
    let protection = required_blob(row, 3, limits)?;
    let origin = stored_origin(row, 4, limits)?;
    Ok(Evidence {
        request_id,
        error,
        raw_digest,
        protection,
        origin,
    })
}

fn validate(
    rpc: &McpRequestId,
    request_id: &[u8],
    error: &[u8],
    raw_digest: String,
    limits: &Limits,
) -> Result<McpRpcError, StoreError> {
    if hash_bytes(error).to_string() != raw_digest
        || McpRequestId::from_value(&cbor::decode(request_id, limits)?)
            .map_err(|_| StoreError::Corrupt)?
            != *rpc
    {
        return Err(StoreError::Corrupt);
    }
    let error = McpRpcError::from_bytes(error, limits).map_err(|_| StoreError::Corrupt)?;
    Ok(error)
}

fn links(
    db: &Db,
    scope: Scope<'_>,
    id: Digest,
    error: &McpRpcError,
    limits: &Limits,
) -> Result<Vec<Digest>, StoreError> {
    let required = McpUrlRequiredError::parse(error, limits.max_document_bytes, limits)
        .map_err(|_| StoreError::Corrupt)?
        .ok_or(StoreError::Corrupt)?;
    let mut statement = db.prepare(
        "SELECT ordinal,url_id FROM mcp_url_required_links WHERE error_id=?1 ORDER BY ordinal",
    )?;
    let mut rows = statement.query([id.to_string()])?;
    let mut interactions = Vec::new();
    while let Some(row) = rows.next()? {
        interactions.push(link(row, scope, &required, interactions.len(), limits)?);
    }
    if interactions.len() != required.interactions().len() {
        return Err(StoreError::Corrupt);
    }
    Ok(interactions)
}

fn link(
    row: &rusqlite::Row<'_>,
    scope: Scope<'_>,
    required: &McpUrlRequiredError,
    index: usize,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    let ordinal = row.get::<_, usize>(0)?;
    let url: Digest = row
        .get::<_, String>(1)?
        .parse()
        .map_err(|_| StoreError::Corrupt)?;
    if ordinal != index
        || required
            .interactions()
            .get(ordinal)
            .map(|request| url_id(scope, request.elicitation_id(), limits))
            .transpose()?
            != Some(url)
    {
        return Err(StoreError::Corrupt);
    }
    Ok(url)
}
