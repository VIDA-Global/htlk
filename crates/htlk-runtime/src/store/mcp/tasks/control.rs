//! Bound task listing and retain delivery attempts separately from task status.
use super::*;

impl SqliteStore {
    /// Reads and transactionally synchronizes a task with saved interaction facts.
    /// A new live epoch may retrieve an old epoch's tasks only for the same exact
    /// owner generation and server. Neither lookup nor recovery dispatches work.
    ///
    /// # Errors
    /// Returns stale authority, missing/expired task, corruption or store failure.
    pub async fn mcp_received_task(
        &self,
        owner: &McpOwner,
        session: Digest,
        server: Digest,
        task_id: &str,
        now_ms: i64,
    ) -> Result<McpReceivedTask, StoreError> {
        timestamp(now_ms)?;
        self.check_text(task_id)?;
        let (owner, task_id, limits) = (
            owner.clone(),
            task_id.to_owned(),
            self.config.limits.clone(),
        );
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                task_session(&tx, &owner, session, server)?;
                let task = current_task(&tx, &owner, server, &task_id, now, &limits)?;
                tx.commit()?;
                Ok(task)
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Lists one finite owner/server-scoped page, excluding expired retention.
    /// Cursor validation never parses or normalizes an opaque token.
    ///
    /// # Errors
    /// Returns invalid cursor/bounds, stale authority or storage failure.
    pub async fn mcp_received_tasks(
        &self,
        owner: &McpOwner,
        source: McpReceiverSession,
        cursor: Option<&str>,
        page_size: usize,
        now_ms: i64,
    ) -> Result<McpReceivedTaskPage, StoreError> {
        let count = self.page_size(page_size)?;
        timestamp(now_ms)?;
        if let Some(cursor) = cursor {
            self.check_text(cursor)?;
        }
        let cursor = cursor.map(str::to_owned);
        self.receiver_write(owner, source, now_ms, move |receiver| {
            receiver.page(cursor, count)
        })
        .await
    }

    /// Records sending the stable CreateTaskResult separately from delivery of an
    /// underlying interaction reply. Lost transport acceptance never permits work
    /// redispatch. HTTP acceptance is not proof of application consumption.
    ///
    /// # Errors
    /// Returns stale authority, acceptance without a send attempt, or storage failure.
    pub async fn record_mcp_received_task_acceptance_delivery(
        &self,
        owner: &McpOwner,
        source: McpReceiverSession,
        task_id: &str,
        accepted: bool,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        self.check_text(task_id)?;
        let task_id = task_id.to_owned();
        self.receiver_write(owner, source, now_ms, move |receiver| {
            receiver.delivery(&task_id, accepted)
        })
        .await
    }

    /// Explicitly marks a live task as needing requestor-side input, or resumes
    /// working. Host-user input alone is not requestor-side input. The task must
    /// accompany the corresponding request with related-task metadata.
    ///
    /// # Errors
    /// Returns terminal/expired task or stale authority; terminal states never move.
    pub async fn set_mcp_received_task_input(
        &self,
        owner: &McpOwner,
        source: McpReceiverSession,
        task_id: &str,
        input_required: bool,
        now_ms: i64,
    ) -> Result<McpReceivedTask, StoreError> {
        timestamp(now_ms)?;
        self.check_text(task_id)?;
        let task_id = task_id.to_owned();
        self.receiver_write(owner, source, now_ms, move |receiver| {
            receiver.input(&task_id, input_required)
        })
        .await
    }
}

impl Receiver<'_> {
    fn page(&self, cursor: Option<String>, count: i64) -> Result<McpReceivedTaskPage, StoreError> {
        let ids = self.ids(cursor, count)?;
        let limits = self.limits;
        let more = ids.len() > count as usize;
        let mut tasks = Vec::new();
        let mut bytes = 0usize;
        for id in ids.iter().take(count as usize) {
            let task = self.current(id)?;
            bytes = bytes
                .checked_add(
                    task.result
                        .as_ref()
                        .map_or(0, |r| r.payload.as_bytes().len())
                        + self.row_bytes,
                )
                .ok_or(StoreError::Invalid)?;
            if bytes > limits.max_document_bytes {
                return Err(StoreError::Invalid);
            }
            tasks.push(task);
        }
        let next_cursor = if more {
            tasks.last().map(|task| task.task_id.clone())
        } else {
            None
        };
        Ok(McpReceivedTaskPage { tasks, next_cursor })
    }

    fn ids(&self, cursor: Option<String>, count: i64) -> Result<Vec<String>, StoreError> {
        let Self {
            row_bytes: _,
            tx,
            ref owner,
            source: McpReceiverSession { server, .. },
            now,
            limits,
        } = *self;
        if let Some(cursor) = &cursor {
            load_task(tx, owner, server, cursor, limits)?.ok_or(StoreError::Missing)?;
        }
        let mut statement = tx.prepare("SELECT task_id FROM mcp_received_tasks WHERE owner_key=?1 AND server_digest=?2 AND generation=?3 AND expires_ms>?4 AND task_id>?5 ORDER BY task_id LIMIT ?6")?;
        let ids = statement
            .query_map(
                params![
                    owner.key().to_string(),
                    server.to_string(),
                    owner.generation(),
                    now,
                    cursor.unwrap_or_default(),
                    count + 1
                ],
                |r| r.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        statement.finish();
        Ok(ids)
    }

    fn delivery(&self, task_id: &str, accepted: bool) -> Result<(), StoreError> {
        let Self {
            row_bytes: _,
            tx,
            ref owner,
            source: McpReceiverSession { server, .. },
            now,
            limits,
        } = *self;
        let task = load_task(tx, owner, server, task_id, limits)?.ok_or(StoreError::Missing)?;
        let Some(attempts) = record_attempt(tx, task_id, accepted)? else {
            return Ok(());
        };
        Event {
            interaction: Some(task.interaction_id),
            kind: if accepted {
                "receiver_task_acceptance_accepted"
            } else {
                "receiver_task_acceptance_send"
            },
            now,
            payload: &Value::Integer(attempts),
        }
        .append(tx, owner, limits)?;
        Ok(())
    }

    fn input(&self, task_id: &str, input_required: bool) -> Result<McpReceivedTask, StoreError> {
        let Self {
            tx,
            ref owner,
            now,
            limits,
            ..
        } = *self;
        let task = self.current(task_id)?;
        if task.status.is_terminal() {
            return Err(StoreError::Terminal);
        }
        let status = if input_required {
            McpReceivedTaskStatus::InputRequired
        } else {
            McpReceivedTaskStatus::Working
        };
        if status != task.status {
            tx.execute("UPDATE mcp_received_tasks SET status=?2,updated_ms=?3,revision=revision+1 WHERE task_id=?1", params![task_id,status.as_str(),now])?;
            Event {
                interaction: Some(task.interaction_id),
                kind: "receiver_task_status",
                now,
                payload: &Value::Text(status.as_str().into()),
            }
            .append(tx, owner, limits)?;
        }
        self.load(task_id)
    }
}

fn record_attempt(tx: &Db, task_id: &str, accepted: bool) -> Result<Option<i64>, StoreError> {
    let (attempts,was_accepted): (i64,bool) = tx.query_row("SELECT acceptance_send_attempts,acceptance_accepted FROM mcp_received_tasks WHERE task_id=?1", [task_id], |r| Ok((r.get(0)?,r.get(1)?)))?;
    let Some(attempts) = next_attempt(attempts, was_accepted, accepted)? else {
        return Ok(None);
    };
    tx.execute("UPDATE mcp_received_tasks SET acceptance_send_attempts=?2,acceptance_accepted=?3 WHERE task_id=?1",params![task_id,attempts,accepted || was_accepted])?;
    Ok(Some(attempts))
}

fn next_attempt(
    attempts: i64,
    was_accepted: bool,
    accepted: bool,
) -> Result<Option<i64>, StoreError> {
    if accepted && attempts == 0 {
        return Err(StoreError::Invalid);
    }
    if accepted && was_accepted {
        return Ok(None);
    }
    let attempts = attempts
        .checked_add(i64::from(!accepted))
        .ok_or(StoreError::Invalid)?;
    Ok(Some(attempts))
}
