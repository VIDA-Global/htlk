//! Verify protected task evidence and its digests independently on every read.
use super::*;
use crate::store::db::Row;

pub(super) fn remote_record(
    db: &Db,
    owner: &McpOwner,
    session: Digest,
    server: Digest,
    key: Digest,
    limits: &Limits,
) -> Result<McpRemoteTaskRecord, StoreError> {
    let mut statement=db.prepare("SELECT snapshot,origin_run,origin_invocation,origin_attempt,protection,deadline_ms,expires_ms,acceptance,final_kind,final_payload,snapshot_digest,acceptance_digest,final_digest,result_status,create_error,create_error_digest,task_id FROM mcp_remote_tasks WHERE intent_key=?1 AND owner_key=?2 AND session_id=?3 AND server_digest=?4 AND generation=?5")?;
    let mut rows = statement.query(params![
        key.to_string(),
        owner.key().to_string(),
        session.to_string(),
        server.to_string(),
        owner.generation()
    ])?;
    let row = rows.next()?.ok_or(StoreError::Missing)?;
    decode(row, key, limits)
}

fn decode(row: &Row<'_>, key: Digest, limits: &Limits) -> Result<McpRemoteTaskRecord, StoreError> {
    let origin = origin(row, limits)?;
    let evidence = Evidence { row, limits };
    let task = evidence.task()?;
    let acceptance = evidence.acceptance(task.as_ref())?;
    let final_payload = evidence.payload(task.as_ref())?;
    let Metadata {
        labels,
        result_status,
        create_error,
        deadline_ms,
        expires_ms,
    } = evidence.metadata(task.is_some())?;
    Ok(McpRemoteTaskRecord {
        key,
        task,
        origin,
        labels,
        deadline_ms,
        expires_ms,
        acceptance,
        final_payload,
        result_status,
        create_error,
    })
}

struct Metadata {
    labels: SecurityLabels,
    result_status: Option<crate::mcp::client::McpTaskStatus>,
    create_error: Option<Vec<u8>>,
    deadline_ms: i64,
    expires_ms: Option<i64>,
}

fn origin(row: &Row<'_>, limits: &Limits) -> Result<Option<McpOperationOrigin>, StoreError> {
    let origin = match (
        row.get::<_, Option<String>>(1)?,
        row.get::<_, Option<String>>(2)?,
        row.get::<_, Option<String>>(3)?,
    ) {
        (None, None, None) => None,
        (Some(run), Some(invocation), Some(attempt)) => Some(McpOperationOrigin {
            run_id: RunId::new(run, limits).map_err(StoreError::corrupt)?,
            invocation_id: invocation.parse().map_err(StoreError::corrupt)?,
            attempt_id: attempt.parse().map_err(StoreError::corrupt)?,
        }),
        _ => return Err(StoreError::Corrupt),
    };
    Ok(origin)
}

struct Evidence<'a, 'b> {
    row: &'a Row<'b>,
    limits: &'a Limits,
}

impl Evidence<'_, '_> {
    fn checked(&self, index: usize, digest_index: usize) -> Result<Option<Vec<u8>>, StoreError> {
        let Self { row, limits } = *self;
        let bytes = bounded_blob(row, index, limits)?;
        if bytes.as_ref().map(|b| hash_bytes(b).to_string())
            != row.get::<_, Option<String>>(digest_index)?
        {
            return Err(StoreError::Corrupt);
        }
        Ok(bytes)
    }

    fn task(&self) -> Result<Option<McpTaskState>, StoreError> {
        let limits = self.limits;
        let task = self
            .checked(0, 10)?
            .map(|bytes| {
                McpTaskState::from_document(
                    JsonDocument::new(&bytes, limits).map_err(StoreError::corrupt)?,
                    limits,
                )
                .map_err(StoreError::corrupt)
            })
            .transpose()?;
        if self.row.get::<_, Option<String>>(16)?.as_deref()
            != task.as_ref().map(McpTaskState::task_id)
        {
            return Err(StoreError::Corrupt);
        }
        Ok(task)
    }

    fn acceptance(&self, task: Option<&McpTaskState>) -> Result<Option<Vec<u8>>, StoreError> {
        let acceptance = self.checked(7, 11)?;
        if let (Some(task), Some(acceptance)) = (task, &acceptance) {
            check_initial(task, acceptance, self.limits)?;
        } else if task.is_some() != acceptance.is_some() {
            return Err(StoreError::Corrupt);
        }
        Ok(acceptance)
    }

    fn payload(&self, task: Option<&McpTaskState>) -> Result<Option<(bool, Vec<u8>)>, StoreError> {
        let Self { row, limits } = *self;
        let final_payload = match (row.get::<_, Option<String>>(8)?, self.checked(9, 12)?) {
            (None, None) => None,
            (Some(kind), Some(bytes)) => {
                JsonDocument::new(&bytes, limits).map_err(StoreError::corrupt)?;
                Some((is_execution_error(&kind, &bytes, task, limits)?, bytes))
            },
            _ => return Err(StoreError::Corrupt),
        };
        Ok(final_payload)
    }

    fn metadata(&self, accepted: bool) -> Result<Metadata, StoreError> {
        let Self { row, limits } = *self;
        let protection = bounded_blob(row, 4, limits)?.ok_or(StoreError::Corrupt)?;
        let result_status = status(row)?;
        let create_error = self.creation_error(accepted)?;
        let labels = SecurityLabels::from_value(&cbor::decode(&protection, limits)?, limits)
            .map_err(StoreError::corrupt)?;
        Ok(Metadata {
            labels,
            result_status,
            create_error,
            deadline_ms: row.get(5)?,
            expires_ms: row.get(6)?,
        })
    }

    fn creation_error(&self, accepted: bool) -> Result<Option<Vec<u8>>, StoreError> {
        let limits = self.limits;
        let create_error = self.checked(14, 15)?;
        if let Some(error) = &create_error {
            crate::mcp::client::McpRpcError::from_bytes(error, limits)
                .map_err(StoreError::corrupt)?;
            if accepted {
                return Err(StoreError::Corrupt);
            }
        }
        Ok(create_error)
    }
}

fn is_execution_error(
    kind: &str,
    bytes: &[u8],
    task: Option<&McpTaskState>,
    limits: &Limits,
) -> Result<bool, StoreError> {
    match kind {
        "result" => Ok(false),
        "error" => {
            validate_execution_error(bytes, task.ok_or(StoreError::Corrupt)?, limits)
                .map_err(StoreError::corrupt)?;
            Ok(true)
        },
        _ => Err(StoreError::Corrupt),
    }
}

fn check_initial(
    task: &McpTaskState,
    acceptance: &[u8],
    limits: &Limits,
) -> Result<(), StoreError> {
    let parsed = outcomes::creation_document(acceptance, limits).map_err(StoreError::corrupt)?;
    let initial = map(parsed.value())?
        .get("task")
        .ok_or(StoreError::Corrupt)?;
    let initial = McpTaskState::from_document(
        JsonDocument::from_value(initial, limits).map_err(StoreError::corrupt)?,
        limits,
    )
    .map_err(StoreError::corrupt)?;
    outcomes::check_creation(&initial, &parsed).map_err(StoreError::corrupt)?;
    initial
        .validate_successor(task)
        .map_err(StoreError::corrupt)?;
    Ok(())
}

fn status(row: &Row<'_>) -> Result<Option<crate::mcp::client::McpTaskStatus>, StoreError> {
    let result_status = match row.get::<_, Option<String>>(13)?.as_deref() {
        None => None,
        Some("completed") => Some(crate::mcp::client::McpTaskStatus::Completed),
        Some("failed") => Some(crate::mcp::client::McpTaskStatus::Failed),
        Some("cancelled") => Some(crate::mcp::client::McpTaskStatus::Cancelled),
        _ => return Err(StoreError::Corrupt),
    };
    Ok(result_status)
}
