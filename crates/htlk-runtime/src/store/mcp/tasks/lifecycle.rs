//! Synchronize terminal task status with saved interaction facts under the same lock.
use super::*;

pub(super) struct Completion {
    pub status: McpReceivedTaskStatus,
    pub error: bool,
    pub payload: JsonDocument,
    pub source: Option<Digest>,
}

pub(super) fn current_task(
    db: &Db,
    owner: &McpOwner,
    server: Digest,
    id: &str,
    now: i64,
    limits: &Limits,
) -> Result<McpReceivedTask, StoreError> {
    let task = load_task(db, owner, server, id, limits)?.ok_or(StoreError::Missing)?;
    if now >= task.expires_ms {
        return Err(StoreError::Expired);
    }
    if task.status.is_terminal() {
        return Ok(task);
    }
    synchronize(db, owner, &task, now, limits)?;
    load_task(db, owner, server, id, limits)?.ok_or(StoreError::Corrupt)
}

fn synchronize(
    db: &Db,
    owner: &McpOwner,
    task: &McpReceivedTask,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    let work = interaction(db, owner, task.interaction_id, limits)?.ok_or(StoreError::Corrupt)?;
    if work.session != task.session || work.generation != task.generation {
        return Err(StoreError::Corrupt);
    }
    let Some(completion) = completion(db, owner, task, &work, now, limits)? else {
        return Ok(());
    };
    finish_task(db, owner, task, completion, now, limits)
}

fn completion(
    db: &Db,
    owner: &McpOwner,
    task: &McpReceivedTask,
    work: &McpStoredInteraction,
    now: i64,
    limits: &Limits,
) -> Result<Option<Completion>, StoreError> {
    if work.state == McpWorkState::Result
        || (work.state == McpWorkState::Cancelled && work.reply.is_some())
    {
        return from_reply(work, task, limits).map(Some);
    } else if work.state == McpWorkState::Cancelled || now >= work.deadline_ms {
        let cancelled = work.state == McpWorkState::Cancelled;
        if !cancelled {
            cancel_interaction(db, owner, work.id, now, limits)?;
        }
        return interrupted(task, cancelled, limits).map(Some);
    }
    Ok(None)
}

fn from_reply(
    work: &McpStoredInteraction,
    task: &McpReceivedTask,
    limits: &Limits,
) -> Result<Completion, StoreError> {
    let reply = work.reply.as_ref().ok_or(StoreError::Corrupt)?;
    let parsed = JsonDocument::new(reply, limits).map_err(StoreError::corrupt)?;
    let fields = map(parsed.value())?;
    let (error, value) = match (fields.get("result"), fields.get("error")) {
        (Some(value), None) => (false, value),
        (None, Some(value)) => (true, value),
        _ => return Err(StoreError::Corrupt),
    };
    let payload = related_payload(value, &task.task_id, limits)?;
    let status = reply_status(work, error)?;
    Ok(Completion {
        status,
        error,
        payload,
        source: work.reply_digest,
    })
}

fn reply_status(
    work: &McpStoredInteraction,
    error: bool,
) -> Result<McpReceivedTaskStatus, StoreError> {
    let status = if work.state == McpWorkState::Cancelled {
        if !error {
            return Err(StoreError::Corrupt);
        }
        McpReceivedTaskStatus::Cancelled
    } else if error {
        McpReceivedTaskStatus::Failed
    } else {
        McpReceivedTaskStatus::Completed
    };
    Ok(status)
}

fn interrupted(
    task: &McpReceivedTask,
    cancelled: bool,
    limits: &Limits,
) -> Result<Completion, StoreError> {
    let status = if cancelled {
        McpReceivedTaskStatus::Cancelled
    } else {
        McpReceivedTaskStatus::Failed
    };
    let payload = task_error(
        &task.task_id,
        if cancelled {
            -32800
        } else {
            -32000
        },
        if cancelled {
            "Task cancelled."
        } else {
            "Task execution deadline exceeded."
        },
        limits,
    )?;
    Ok(Completion {
        status,
        error: true,
        payload,
        source: None,
    })
}

pub(super) fn cancel_interaction(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    checked_usage(db, owner)?;
    let work = interaction(db, owner, id, limits)?.ok_or(StoreError::Missing)?;
    if work.state == McpWorkState::Result {
        return Err(StoreError::Terminal);
    }
    if work.state != McpWorkState::Cancelled {
        db.execute("UPDATE mcp_interactions SET state='cancelled',revision=revision+1 WHERE interaction_id=?1", [id.to_string()])?;
        Event {
            interaction: Some(id),
            kind: "work_cancelled",
            now,
            payload: &Value::Bool(work.outstanding),
        }
        .append(db, owner, limits)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_task(
    db: &Db,
    owner: &McpOwner,
    task: &McpReceivedTask,
    completion: Completion,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    let Completion {
        status,
        error,
        payload,
        source,
    } = completion;
    if !status.is_terminal()
        || payload.as_bytes().len() > task.result_capacity
        || now > MAX_PROTOCOL_TIME
    {
        return Err(StoreError::Invalid);
    }
    let digest = payload.digest();
    if db.execute("UPDATE mcp_received_tasks SET status=?2,result_kind=?3,result=?4,result_digest=?5,source_reply_digest=?6,updated_ms=?7,revision=revision+1 WHERE task_id=?1 AND status IN ('working','input_required') AND revision=?8", params![task.task_id,status.as_str(),if error {"error"} else {"result"},payload.as_bytes(),digest.to_string(),source.map(|d| d.to_string()),now.max(task.updated_ms),task.revision])? != 1 { return Err(StoreError::Conflict); }
    Event {
        interaction: Some(task.interaction_id),
        kind: "receiver_task_terminal",
        now,
        payload: &Value::Array(vec![
            Value::Text(task.task_id.clone()),
            Value::Text(status.as_str().into()),
            Value::Text(digest.to_string()),
        ]),
    }
    .append(db, owner, limits)
}
