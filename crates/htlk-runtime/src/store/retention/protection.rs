//! A live consumer or an unelapsed audit interval prevents expiry.
use super::*;

pub(super) fn held(
    tx: &rusqlite::Transaction<'_>,
    run: &RunId,
    id: ArtifactId,
    now: i64,
    audit: i64,
    limits: &Limits,
) -> Result<bool, StoreError> {
    if now < protected_until(tx, run, audit, limits)? {
        return Ok(true);
    }
    consumers_hold(tx, run, &id.to_string(), now, audit, limits)
}

fn consumers_hold(
    tx: &rusqlite::Transaction<'_>,
    run: &RunId,
    id: &str,
    now: i64,
    audit: i64,
    limits: &Limits,
) -> Result<bool, StoreError> {
    let mut statement=tx.prepare("SELECT records.run_id,runs.status,records.payload,records.payload_digest FROM records JOIN runs USING(run_id) ORDER BY records.run_id")?;
    let mut rows = statement.query([])?;
    let mut last_checked = run.to_string();
    while let Some(row) = rows.next()? {
        if let Some(source) = consumer(row, run, &last_checked, id, limits)? {
            if consumer_held(tx, row, &source, now, audit, limits)? {
                return Ok(true);
            }
            last_checked = source;
        }
    }
    Ok(false)
}

fn consumer(
    row: &rusqlite::Row<'_>,
    run: &RunId,
    last: &str,
    id: &str,
    limits: &Limits,
) -> Result<Option<String>, StoreError> {
    let source: String = row.get(0)?;
    if source == run.as_str() || source == last {
        return Ok(None);
    }
    Ok(references(&checkpoint(row, 2, limits)?, id).then_some(source))
}

fn consumer_held(
    tx: &rusqlite::Transaction<'_>,
    row: &rusqlite::Row<'_>,
    source: &str,
    now: i64,
    audit: i64,
    limits: &Limits,
) -> Result<bool, StoreError> {
    if row.get_ref(1)?.as_str().map_err(StoreError::corrupt)? == "running" {
        return Ok(true);
    }
    let run = RunId::new(source.into(), limits).map_err(StoreError::corrupt)?;
    Ok(now < protected_until(tx, &run, audit, limits)?)
}

fn terminal_time(
    tx: &rusqlite::Transaction<'_>,
    run: &RunId,
    limits: &Limits,
) -> Result<i64, StoreError> {
    let mut statement=tx.prepare("SELECT event_type,timestamp_ms,payload FROM journal WHERE run_id=?1 AND event_type IN ('run_initialized','records_committed') ORDER BY sequence")?;
    let mut rows = statement.query([run.as_str()])?;
    while let Some(row) = rows.next()? {
        if terminal(row, limits)? {
            let time: i64 = row.get(1)?;
            timestamp(time).map_err(StoreError::corrupt)?;
            return Ok(time);
        }
    }
    Err(StoreError::Corrupt)
}

fn terminal(row: &rusqlite::Row<'_>, limits: &Limits) -> Result<bool, StoreError> {
    let kind: String = row.get(0)?;
    let bytes = row.get_ref(2)?.as_blob().map_err(StoreError::corrupt)?;
    let value = cbor::decode(bytes, limits).map_err(StoreError::corrupt)?;
    let Value::Array(parts) = value else {
        return Err(StoreError::Corrupt);
    };
    let body = parts
        .get(if kind == "run_initialized" {
            0
        } else {
            2
        })
        .ok_or(StoreError::Corrupt)?;
    let Value::Array(body) = body else {
        return Err(StoreError::Corrupt);
    };
    Ok(matches!(body.get(1), Some(Value::Text(_))))
}

fn protected_until(
    tx: &rusqlite::Transaction<'_>,
    run: &RunId,
    audit: i64,
    limits: &Limits,
) -> Result<i64, StoreError> {
    let mut statement=tx.prepare("SELECT payload,payload_digest FROM records WHERE run_id=?1 AND family='usage' AND record_id='run'")?;
    let mut rows = statement.query([run.as_str()])?;
    let audit = if let Some(row) = rows.next()? {
        let Value::Map(usage) = checkpoint(row, 0, limits)? else {
            return Err(StoreError::Corrupt);
        };
        match usage.get("audit_retention_ms") {
            Some(Value::Integer(saved)) if *saved > 0 => audit.max(*saved),
            None => audit,
            _ => return Err(StoreError::Corrupt),
        }
    } else {
        audit
    };
    Ok(terminal_time(tx, run, limits)?.saturating_add(audit))
}

fn references(value: &Value, id: &str) -> bool {
    match value {
        Value::Text(s) => s == id,
        Value::Array(a) => a.iter().any(|v| references(v, id)),
        Value::Map(m) => m.iter().any(|(_, v)| references(v, id)),
        _ => false,
    }
}
