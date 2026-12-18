//! SQL state transitions shared by the fenced store facade and independent SQLite
//! fault tests. Every mutating function requires an already-authorized transaction;
//! the store facade owns BEGIN IMMEDIATE and parent owner/session checks.
use super::state_db as rusqlite;
use super::state_db::{Connection as Db, OptionalExtension, params};
use crate::{
    mcp::client::{
        McpOperationOrigin, McpOwner, McpRequestId, McpRpcError, McpStoredUrlInteraction,
        McpStoredUrlRequiredError, McpUrlCompletion, McpUrlConsent, McpUrlRequest,
        McpUrlRequiredError,
    },
    records::SecurityLabels,
    store::StoreError,
};
use htlk_executable::{
    JsonDocument,
    cbor::{self, Limits, Value},
    digest::{Digest, hash_bytes},
};
pub(super) mod consent;
mod registration;
#[cfg(test)]
mod tests;
pub(super) use consent::{Decision, respond};
pub(super) use registration::{Registration, register, required};

/// Exact scope supplied only after the parent transaction checks authority.
#[derive(Clone, Copy)]
pub(super) struct Scope<'a> {
    pub owner: &'a McpOwner,
    pub server: Digest,
    pub session: Digest,
}

fn digest(
    domain: &str,
    scope: Scope<'_>,
    key: Value,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    Ok(hash_bytes(&cbor::encode(
        &Value::Array(vec![
            Value::Text(format!("htlk.mcp-url-{domain}/1")),
            Value::Text(scope.owner.key().to_string()),
            Value::Text(scope.server.to_string()),
            Value::Text(scope.session.to_string()),
            key,
        ]),
        limits,
    )?))
}

fn url_id(scope: Scope<'_>, id: &str, limits: &Limits) -> Result<Digest, StoreError> {
    digest("interaction", scope, Value::Text(id.into()), limits)
}

fn error_id(scope: Scope<'_>, id: &McpRequestId, limits: &Limits) -> Result<Digest, StoreError> {
    digest("required-error", scope, id.to_value(), limits)
}

fn protection(labels: &SecurityLabels, limits: &Limits) -> Result<Vec<u8>, StoreError> {
    let bytes = cbor::encode(
        &labels.to_value(limits).map_err(|_| StoreError::Invalid)?,
        limits,
    )?;
    if bytes.len() > limits.max_document_bytes / 8 {
        return Err(StoreError::Invalid);
    }
    Ok(bytes)
}

fn labels(bytes: &[u8], limits: &Limits) -> Result<SecurityLabels, StoreError> {
    if bytes.len() > limits.max_document_bytes / 8 {
        return Err(StoreError::Corrupt);
    }
    SecurityLabels::from_value(&cbor::decode(bytes, limits)?, limits)
        .map_err(|_| StoreError::Corrupt)
}

fn bounded(bytes: &[u8], limits: &Limits) -> Result<(), StoreError> {
    if bytes.len() > limits.max_document_bytes / 8 {
        return Err(StoreError::Invalid);
    }
    Ok(())
}

fn blob(
    row: &rusqlite::Row<'_>,
    column: usize,
    limits: &Limits,
) -> Result<Option<Vec<u8>>, StoreError> {
    use rusqlite::types::ValueRef;
    match row.get_ref(column)? {
        ValueRef::Null => Ok(None),
        ValueRef::Blob(bytes) if bytes.len() <= limits.max_document_bytes / 8 => {
            Ok(Some(bytes.to_vec()))
        },
        _ => Err(StoreError::Corrupt),
    }
}

fn capacity(db: &Db, table: &str, owner: &McpOwner, maximum: usize) -> Result<(), StoreError> {
    if maximum == 0 || maximum > i64::MAX as usize {
        return Err(StoreError::Invalid);
    }
    // Table is a private implementation constant, never remote input.
    let count: i64 = db.query_row(
        &format!("SELECT count(*) FROM {table} WHERE owner_key=?1"),
        [owner.key().to_string()],
        |r| r.get(0),
    )?;
    if count >= maximum as i64 {
        return Err(StoreError::Invalid);
    }
    Ok(())
}

pub(super) fn complete(
    db: &Db,
    scope: Scope<'_>,
    elicitation: &str,
    now: i64,
    limits: &Limits,
) -> Result<McpUrlCompletion, StoreError> {
    let id = url_id(scope, elicitation, limits)?;
    let changed = db.execute(
        "UPDATE mcp_url_interactions SET completed_ms=?2 WHERE url_id=?1 AND completed_ms IS NULL",
        params![id.to_string(), now],
    )?;
    Ok(if changed == 0 {
        McpUrlCompletion::Ignored
    } else {
        McpUrlCompletion::Recorded { interaction_id: id }
    })
}

mod errors;
mod inspection;
pub(super) use errors::original_error;
pub(super) use inspection::inspect;

fn required_blob(
    row: &rusqlite::Row<'_>,
    index: usize,
    limits: &Limits,
) -> Result<Vec<u8>, StoreError> {
    blob(row, index, limits)?.ok_or(StoreError::Corrupt)
}

fn stored_origin(
    row: &rusqlite::Row<'_>,
    index: usize,
    limits: &Limits,
) -> Result<Option<McpOperationOrigin>, StoreError> {
    decode_origin(blob(row, index, limits)?.as_deref(), limits)
}

fn decode_origin(
    bytes: Option<&[u8]>,
    limits: &Limits,
) -> Result<Option<McpOperationOrigin>, StoreError> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let Value::Array(values) = cbor::decode(bytes, limits)? else {
        return Err(StoreError::Corrupt);
    };
    let [
        Value::Text(run),
        Value::Text(invocation),
        Value::Text(attempt),
    ] = values.as_slice()
    else {
        return Err(StoreError::Corrupt);
    };
    Ok(Some(McpOperationOrigin {
        run_id: crate::identity::RunId::new(run.clone(), limits)
            .map_err(|_| StoreError::Corrupt)?,
        invocation_id: invocation.parse().map_err(|_| StoreError::Corrupt)?,
        attempt_id: attempt.parse().map_err(|_| StoreError::Corrupt)?,
    }))
}

pub(super) fn set_origin(
    db: &Db,
    id: Digest,
    origin: Option<&McpOperationOrigin>,
    required_error: bool,
    limits: &Limits,
) -> Result<(), StoreError> {
    let (table, column) = if required_error {
        ("mcp_url_required_errors", "error_id")
    } else {
        ("mcp_url_interactions", "url_id")
    };
    let previous: Option<Vec<u8>> = db.query_row(
        &format!("SELECT origin FROM {table} WHERE {column}=?1"),
        [id.to_string()],
        |row| row.get(0),
    )?;
    if previous.is_some() && decode_origin(previous.as_deref(), limits)?.as_ref() != origin {
        return Err(StoreError::IdempotencyConflict);
    }
    let encoded = origin
        .map(|origin| {
            cbor::encode(
                &Value::Array(vec![
                    Value::Text(origin.run_id.as_str().into()),
                    Value::Text(origin.invocation_id.to_string()),
                    Value::Text(origin.attempt_id.to_string()),
                ]),
                limits,
            )
        })
        .transpose()?;
    db.execute(
        &format!("UPDATE {table} SET origin=?2 WHERE {column}=?1"),
        params![id.to_string(), encoded],
    )?;
    Ok(())
}

pub(super) fn required_origin(
    db: &Db,
    scope: Scope<'_>,
    rpc: &McpRequestId,
    origin: Option<&McpOperationOrigin>,
    limits: &Limits,
) -> Result<(), StoreError> {
    set_origin(db, error_id(scope, rpc, limits)?, origin, true, limits)
}
