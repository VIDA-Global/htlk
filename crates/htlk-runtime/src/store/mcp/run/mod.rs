//! Client work shares the existing run journal, authority and ancestor reservations.
use super::*;
use crate::identity::{AttemptId, InvocationId};
use crate::mcp::client::McpOperationOrigin;
use htlk_executable::ExecutionLimits;
use std::collections::BTreeSet;
mod accounting;
mod admission;
mod recovery;
pub(super) use accounting::{release, reserve};
pub(super) use admission::{Admission, admit};
pub(super) use recovery::validate;

fn record(
    db: &Db,
    run: &RunId,
    family: RecordFamily,
    id: &str,
    limits: &Limits,
) -> Result<StoredRecord, StoreError> {
    let mut statement = db.prepare(
        "SELECT revision,final,payload FROM records WHERE run_id=?1 AND family=?2 AND record_id=?3",
    )?;
    let mut rows = statement.query(params![run.as_str(), family.as_str(), id])?;
    let row = rows.next()?.ok_or(StoreError::Missing)?;
    Ok(StoredRecord {
        key: RecordKey {
            family,
            id: id.into(),
        },
        revision: row.get(0)?,
        final_record: row.get(1)?,
        payload: cbor::decode(
            row.get_ref(2)?.as_blob().map_err(|_| StoreError::Corrupt)?,
            limits,
        )?,
    })
}
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, StoreError> {
    if let Value::Text(text) = field(map(value)?, key)? {
        Ok(text)
    } else {
        Err(StoreError::Corrupt)
    }
}
fn number(value: &Value, key: &str) -> Result<i64, StoreError> {
    if let Value::Integer(value) = field(map(value)?, key)? {
        Ok(*value)
    } else {
        Err(StoreError::Corrupt)
    }
}
fn protection(value: &Value, limits: &Limits) -> Result<SecurityLabels, StoreError> {
    match map(value)?.get("influence_labels") {
        Some(value) => SecurityLabels::from_value(value, limits).map_err(|_| StoreError::Corrupt),
        None => Ok(SecurityLabels::default()),
    }
}
fn parent(
    db: &Db,
    run: &RunId,
    scope: &StoredRecord,
    limits: &Limits,
) -> Result<Option<StoredRecord>, StoreError> {
    Ok(match map(&scope.payload)?.get("parent_invocation") {
        Some(Value::Text(parent)) => {
            Some(record(db, run, RecordFamily::Invocation, parent, limits)?)
        }
        None | Some(Value::Null) => None,
        _ => return Err(StoreError::Corrupt),
    })
}
fn server_matches(db: &Db, session: Digest, attempt: &StoredRecord) -> Result<(), StoreError> {
    let server: String = db.query_row(
        "SELECT server_digest FROM mcp_epochs WHERE session_id=?1",
        [session.to_string()],
        |row| row.get(0),
    )?;
    if text(&attempt.payload, "server_digest")? != server {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
