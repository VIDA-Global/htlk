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

fn checkpoint(row: &rusqlite::Row<'_>, index: usize, limits: &Limits) -> Result<Value, StoreError> {
    let bytes = row.get_ref(index)?.as_blob().map_err(StoreError::corrupt)?;
    let digest = row
        .get_ref(index + 1)?
        .as_str()
        .map_err(StoreError::corrupt)?;
    if bytes.len() > limits.max_document_bytes
        || htlk_executable::digest::hash_bytes(bytes).to_string() != digest
    {
        return Err(StoreError::Corrupt);
    }
    cbor::decode(bytes, limits).map_err(StoreError::corrupt)
}

pub(super) fn expired(
    db: &rusqlite::Connection,
    id: ArtifactId,
    limits: &Limits,
) -> Result<Option<i64>, StoreError> {
    // Most references are live. Avoid a server cursor for a negative probe.
    // Positive probes still require the full digest and uniqueness checks.
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM records WHERE family='tombstone' AND record_id=?1)",
        [id.to_string()],
        |row| row.get(0),
    )?;
    if !present {
        return Ok(None);
    }
    read_tombstone(db, id, limits)
}

fn read_tombstone(
    db: &rusqlite::Connection,
    id: ArtifactId,
    limits: &Limits,
) -> Result<Option<i64>, StoreError> {
    let mut statement =
        db.prepare("SELECT final,payload,payload_digest FROM records WHERE family='tombstone' AND record_id=?1")?;
    let mut rows = statement.query([id.to_string()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    if !row.get::<_, bool>(0)? {
        return Err(StoreError::Corrupt);
    }
    let value = checkpoint(row, 1, limits)?;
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
    timestamp(*time).map_err(StoreError::corrupt)?;
    Ok(*time)
}

pub(super) fn check_references(
    tx: &rusqlite::Transaction<'_>,
    writes: &[RecordWrite],
    limits: &Limits,
) -> Result<(), StoreError> {
    visit_references(writes, |id| {
        if expired(tx, id, limits)?.is_some() {
            return Err(StoreError::Expired);
        }
        Ok(())
    })
}

pub(super) fn visit_references(
    writes: &[RecordWrite],
    mut visit: impl FnMut(ArtifactId) -> Result<(), StoreError>,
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
            check_manifest(manifest, &mut visit)?;
        }
    }
    Ok(())
}

fn check_manifest(
    manifest: &cbor::Map,
    visit: &mut impl FnMut(ArtifactId) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    for (_, entry) in manifest.iter() {
        let Value::Map(entry) = entry else {
            continue;
        };
        if let Some(Value::Text(id)) = entry.get("artifact_id") {
            let id: ArtifactId = id.parse().map_err(StoreError::corrupt)?;
            visit(id)?;
        }
    }
    Ok(())
}
