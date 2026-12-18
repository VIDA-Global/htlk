//! Validate stored state against the original callback or exact local failure.
use super::*;
use crate::store::db::Row;

pub(super) fn load_task(
    db: &Db,
    owner: &McpOwner,
    server: Digest,
    id: &str,
    limits: &Limits,
) -> Result<Option<McpReceivedTask>, StoreError> {
    let mut statement = db.prepare("SELECT interaction_id,session_id,method,generation,created_ms,updated_ms,expires_ms,ttl_ms,poll_interval_ms,status,revision,result_capacity,result_kind,result,result_digest,source_reply_digest FROM mcp_received_tasks WHERE task_id=?1 AND owner_key=?2 AND server_digest=?3 AND generation=?4")?;
    let mut rows = statement.query(params![
        id,
        owner.key().to_string(),
        server.to_string(),
        owner.generation()
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let task = decode(row, server, id, limits)?;
    validate(&task)?;
    if let Some(result) = &task.result {
        check_result(db, owner, &task, result, limits)?;
    }
    Ok(Some(task))
}

fn capacity(row: &Row<'_>, id: &str, limits: &Limits) -> Result<usize, StoreError> {
    let result_capacity: usize = row.get(11)?;
    if result_capacity > limits.max_document_bytes / 4
        || id.len() != 64
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(StoreError::Corrupt);
    }
    Ok(result_capacity)
}

fn result(
    row: &Row<'_>,
    id: &str,
    result_capacity: usize,
    limits: &Limits,
) -> Result<Option<McpReceivedTaskResult>, StoreError> {
    let result = match (row.get::<_, Option<String>>(12)?, row.get_ref(13)?) {
        (None, rusqlite::types::ValueRef::Null) => None,
        (Some(kind), rusqlite::types::ValueRef::Blob(bytes)) if bytes.len() <= result_capacity => {
            let payload = JsonDocument::new(bytes, limits).map_err(StoreError::corrupt)?;
            check_related(row, &payload, id)?;
            Some(evidence(row, kind, payload)?)
        },
        _ => return Err(StoreError::Corrupt),
    };
    Ok(result)
}

fn check_related(row: &Row<'_>, payload: &JsonDocument, id: &str) -> Result<(), StoreError> {
    if payload.digest().to_string() != row.get::<_, String>(14)? {
        return Err(StoreError::Corrupt);
    }
    let meta = map(field(map(payload.value())?, "_meta")?)?;
    if field(map(field(meta, RELATED_TASK)?)?, "taskId")? != &Value::Text(id.into()) {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

fn evidence(
    row: &Row<'_>,
    kind: String,
    payload: JsonDocument,
) -> Result<McpReceivedTaskResult, StoreError> {
    Ok(McpReceivedTaskResult {
        is_error: match kind.as_str() {
            "result" => false,
            "error" => true,
            _ => return Err(StoreError::Corrupt),
        },
        payload,
        source_reply_digest: row
            .get::<_, Option<String>>(15)?
            .map(|v| v.parse().map_err(StoreError::corrupt))
            .transpose()?,
    })
}

struct Timing {
    created_ms: i64,
    updated_ms: i64,
    expires_ms: i64,
    ttl_ms: u64,
    poll_interval_ms: u64,
}

fn timing(row: &Row<'_>) -> Result<Timing, StoreError> {
    Ok(Timing {
        created_ms: row.get(4)?,
        updated_ms: row.get(5)?,
        expires_ms: row.get(6)?,
        ttl_ms: row.get(7)?,
        poll_interval_ms: row.get(8)?,
    })
}

fn digest(row: &Row<'_>, column: usize) -> Result<Digest, StoreError> {
    row.get::<_, String>(column)?
        .parse()
        .map_err(StoreError::corrupt)
}

fn decode(
    row: &Row<'_>,
    server: Digest,
    id: &str,
    limits: &Limits,
) -> Result<McpReceivedTask, StoreError> {
    let result_capacity = capacity(row, id, limits)?;
    let result = result(row, id, result_capacity, limits)?;
    let interaction_id = digest(row, 0)?;
    let session = digest(row, 1)?;
    let method = row.get(2)?;
    let generation = row.get(3)?;
    let Timing {
        created_ms,
        updated_ms,
        expires_ms,
        ttl_ms,
        poll_interval_ms,
    } = timing(row)?;
    let (status, revision) = status(row)?;
    Ok(McpReceivedTask {
        task_id: id.into(),
        interaction_id,
        session,
        server,
        method,
        generation,
        created_ms,
        updated_ms,
        expires_ms,
        ttl_ms,
        poll_interval_ms,
        status,
        revision,
        result_capacity,
        result,
    })
}

fn status(row: &Row<'_>) -> Result<(McpReceivedTaskStatus, i64), StoreError> {
    Ok((
        McpReceivedTaskStatus::parse(&row.get::<_, String>(9)?)?,
        row.get(10)?,
    ))
}

fn validate(task: &McpReceivedTask) -> Result<(), StoreError> {
    if task.status.is_terminal() != task.result.is_some()
        || task.created_ms < 0
        || task.updated_ms < task.created_ms
        || task.updated_ms > MAX_PROTOCOL_TIME
        || task.expires_ms > MAX_PROTOCOL_TIME
        || task.created_ms.checked_add(task.ttl_ms as i64) != Some(task.expires_ms)
        || task.poll_interval_ms == 0
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

fn check_result(
    db: &Db,
    owner: &McpOwner,
    task: &McpReceivedTask,
    result: &McpReceivedTaskResult,
    limits: &Limits,
) -> Result<(), StoreError> {
    let id = &task.task_id;
    if result.is_error != (task.status != McpReceivedTaskStatus::Completed) {
        return Err(StoreError::Corrupt);
    }
    if let Some(source) = result.source_reply_digest {
        let work = source_work(db, owner, task, source, limits)?;
        verify_reply(&work, id, result, limits)?;
    } else {
        let (code, message) = match task.status {
            McpReceivedTaskStatus::Cancelled => (-32800, "Task cancelled."),
            McpReceivedTaskStatus::Failed => (-32000, "Task execution deadline exceeded."),
            _ => return Err(StoreError::Corrupt),
        };
        if task_error(id, code, message, limits)?.digest() != result.payload.digest() {
            return Err(StoreError::Corrupt);
        }
    }
    Ok(())
}

fn source_work(
    db: &Db,
    owner: &McpOwner,
    task: &McpReceivedTask,
    source: Digest,
    limits: &Limits,
) -> Result<McpStoredInteraction, StoreError> {
    let work = interaction(db, owner, task.interaction_id, limits)?.ok_or(StoreError::Corrupt)?;
    if work.reply_digest != Some(source)
        || !(work.state == McpWorkState::Result
            || (work.state == McpWorkState::Cancelled
                && task.status == McpReceivedTaskStatus::Cancelled))
        || work.session != task.session
        || work.generation != task.generation
    {
        return Err(StoreError::Corrupt);
    }
    Ok(work)
}

fn verify_reply(
    work: &McpStoredInteraction,
    id: &str,
    result: &McpReceivedTaskResult,
    limits: &Limits,
) -> Result<(), StoreError> {
    let reply = JsonDocument::new(work.reply.as_deref().ok_or(StoreError::Corrupt)?, limits)
        .map_err(StoreError::corrupt)?;
    let original = field(
        map(reply.value())?,
        if result.is_error {
            "error"
        } else {
            "result"
        },
    )?;
    if related_payload(original, id, limits)?.digest() != result.payload.digest() {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
