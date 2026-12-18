//! Collect change identities across savepoints, with a bounded pending batch.
use super::*;

#[derive(Default)]
pub(crate) struct ProjectionBatch {
    pub(super) events: Vec<(String, Vec<RecordKey>)>,
    bytes: usize,
    #[cfg(feature = "postgres")]
    pub(super) publication: Option<(std::time::Instant, std::time::Instant, u64)>,
}

impl ProjectionBatch {
    #[cfg(feature = "postgres")]
    pub(crate) fn publication_sample(
        &mut self,
        statements: u64,
    ) -> Option<StorePublicationMetrics> {
        let (started, locked, before) = self.publication.take()?;
        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        Some(StorePublicationMetrics {
            commits: 1,
            acquire_ns: ns(locked.duration_since(started)),
            hold_ns: ns(locked.elapsed()),
            statements: statements.wrapping_sub(before),
        })
    }

    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    pub(crate) fn mark(&self) -> (usize, usize) {
        (self.events.len(), self.bytes)
    }

    pub(crate) fn restore(&mut self, (count, bytes): (usize, usize)) {
        self.events.truncate(count);
        self.bytes = bytes;
    }
}

// Decode only the journal's change identities now. The physical commit reads
// final versions and publishes one boundary, even across released savepoints.
pub(in super::super) fn project(
    tx: &rusqlite::Transaction<'_>,
    run: &str,
    kind: &str,
    payload: &[u8],
    limits: &Limits,
) -> Result<(), StoreError> {
    let (keys, bytes) = identities(run, kind, payload, limits)?;
    let mut pending = tx.projection().ok_or(StoreError::Database)?.borrow_mut();
    let total = pending
        .bytes
        .checked_add(bytes)
        .ok_or(StoreError::Invalid)?;
    if total > limits.max_document_bytes.saturating_mul(16) {
        return Err(StoreError::Invalid);
    }
    pending.bytes = total;
    pending.events.push((run.into(), keys));
    Ok(())
}

fn identities(
    run: &str,
    kind: &str,
    payload: &[u8],
    limits: &Limits,
) -> Result<(Vec<RecordKey>, usize), StoreError> {
    let mut keys = Vec::new();
    let value = cbor::decode(payload, limits).map_err(StoreError::corrupt)?;
    let body = body(kind, &value)?;
    let mut bytes = run.len().saturating_add(128);
    if let Some(body) = body {
        for write in array(array(body)?.first().ok_or(StoreError::Corrupt)?)? {
            let key = record_key(write)?;
            bytes = bytes.saturating_add(key.id.len()).saturating_add(64);
            keys.push(key);
        }
    }
    Ok((keys, bytes))
}

fn body<'a>(kind: &str, value: &'a Value) -> Result<Option<&'a Value>, StoreError> {
    let body = match kind {
        "run_initialized" => array(value)?.first(),
        "records_committed" => array(value)?.get(2),
        "terminal_receipt" | "artifact_expired" => Some(value),
        "run_created" | "ownership_acquired" | "ownership_renewed" | "ownership_parked" => None,
        _ => return Err(StoreError::Corrupt),
    };
    Ok(body)
}

fn record_key(write: &Value) -> Result<RecordKey, StoreError> {
    let fields = array(write)?;
    let (Some(Value::Text(family)), Some(Value::Text(id))) = (fields.first(), fields.get(1)) else {
        return Err(StoreError::Corrupt);
    };
    Ok(RecordKey {
        family: RecordFamily::parse(family)?,
        id: id.clone(),
    })
}

fn array(value: &Value) -> Result<&[Value], StoreError> {
    if let Value::Array(items) = value {
        Ok(items)
    } else {
        Err(StoreError::Corrupt)
    }
}
