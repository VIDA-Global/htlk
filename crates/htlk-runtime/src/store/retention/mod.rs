//! Terminal retention decisions share SQLite authority with new input references.
use super::*;
use crate::{
    artifact::ArtifactMetadata,
    identity::ArtifactId,
    retention::{GarbageCollection, RetentionDisposition},
};
mod collection;
mod expiry;
mod protection;
fn decode(row: &rusqlite::Row<'_>, index: usize, limits: &Limits) -> Result<Value, StoreError> {
    let bytes = row
        .get_ref(index)?
        .as_blob()
        .map_err(|_| StoreError::Corrupt)?;
    cbor::decode(bytes, limits).map_err(|_| StoreError::Corrupt)
}
pub(super) fn expired(
    db: &rusqlite::Connection,
    id: ArtifactId,
    limits: &Limits,
) -> Result<Option<i64>, StoreError> {
    let mut statement =
        db.prepare("SELECT final,payload FROM records WHERE family='tombstone' AND record_id=?1")?;
    let mut rows = statement.query([id.to_string()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    if !row.get::<_, bool>(0)? {
        return Err(StoreError::Corrupt);
    }
    let value = decode(row, 1, limits)?;
    let time = tombstone(value, id)?;
    if rows.next()?.is_some() {
        return Err(StoreError::Corrupt);
    }
    Ok(Some(time))
}
fn tombstone(value: Value, id: ArtifactId) -> Result<i64, StoreError> {
    let Value::Map(value) = value else {
        return Err(StoreError::Corrupt);
    };
    if value.get("artifact_id") != Some(&Value::Text(id.to_string()))
        || value.get("reason") != Some(&Value::Text("retention_expired".into()))
    {
        return Err(StoreError::Corrupt);
    }
    let Some(Value::Integer(time)) = value.get("expired_at_ms") else {
        return Err(StoreError::Corrupt);
    };
    timestamp(*time).map_err(|_| StoreError::Corrupt)?;
    Ok(*time)
}
pub(super) fn check_references(
    tx: &rusqlite::Transaction<'_>,
    writes: &[RecordWrite],
    limits: &Limits,
) -> Result<(), StoreError> {
    for write in writes
        .iter()
        .filter(|w| matches!(w.key.family, RecordFamily::Scope | RecordFamily::Invocation))
    {
        let Value::Map(payload) = &write.payload else {
            continue;
        };
        for name in ["inputs", "outputs", "carried", "next"] {
            let Some(Value::Map(manifest)) = payload.get(name) else {
                continue;
            };
            check_manifest(tx, manifest, limits)?;
        }
    }
    Ok(())
}
fn check_manifest(
    tx: &rusqlite::Transaction<'_>,
    manifest: &cbor::Map,
    limits: &Limits,
) -> Result<(), StoreError> {
    for (_, entry) in manifest.iter() {
        let Value::Map(entry) = entry else { continue };
        if let Some(Value::Text(id)) = entry.get("artifact_id") {
            let id: ArtifactId = id.parse().map_err(|_| StoreError::Corrupt)?;
            if expired(tx, id, limits)?.is_some() {
                return Err(StoreError::Expired);
            }
        }
    }
    Ok(())
}
