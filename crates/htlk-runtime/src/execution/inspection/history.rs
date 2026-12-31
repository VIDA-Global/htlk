//! Expose changed keys only after checking the run's current protection.
use super::*;
use crate::store::JournalEntry;

impl Runtime {
    /// Inspects committed audit summaries without exposing raw parameters/results.
    /// Stable sequence checks and complete current protection prevent torn history.
    ///
    /// # Errors
    /// Returns denial, unknown run, invalid cursor/page or corrupt event metadata.
    pub async fn inspect_history(
        &self,
        context: &HostContext,
        run: &RunId,
        after: i64,
        page_size: usize,
    ) -> Result<HistoryPage, RuntimeError> {
        for _ in 0..self.tuning.inspection_attempts {
            let header = self.store.run_header(run).await?;
            let labels = self.store.record_protection(run).await?;
            self.policy.authorize(
                context,
                Authorization::InspectRun {
                    run_id: run,
                    labels: &labels,
                },
            )?;
            let events = self.store.journal(run, after, page_size).await?;
            let entries = events
                .into_iter()
                .map(summary)
                .collect::<Result<Vec<_>, _>>()?;
            if self.store.run_header(run).await?.sequence == header.sequence {
                let next = entries.last().map(|e| e.sequence);
                return Ok(HistoryPage { entries, next });
            }
        }
        Err(RuntimeError::failure(FailureCode::Fenced))
    }
}

fn summary(entry: JournalEntry) -> Result<HistoryEntry, RuntimeError> {
    let changed_records = changes(&entry)?;
    Ok(HistoryEntry {
        sequence: entry.sequence,
        event: entry.event,
        actor: entry.actor,
        timestamp_ms: entry.timestamp_ms,
        causation: entry.causation,
        changed_records,
    })
}

fn changes(entry: &JournalEntry) -> Result<Vec<RecordKey>, RuntimeError> {
    let body = event_body(entry);
    if let Some(Value::Array(body)) = body
        && let Some(Value::Array(writes)) = body.first()
    {
        return writes.iter().map(changed_key).collect();
    }
    Ok(Vec::new())
}

fn event_body(entry: &JournalEntry) -> Option<&Value> {
    match entry.event {
        JournalEvent::RecordsCommitted => match &entry.payload {
            Value::Array(a) => a.get(2),
            _ => None,
        },
        JournalEvent::RunInitialized => match &entry.payload {
            Value::Array(a) => a.first(),
            _ => None,
        },
        JournalEvent::TerminalReceipt | JournalEvent::ArtifactExpired => Some(&entry.payload),
        _ => None,
    }
}

fn changed_key(write: &Value) -> Result<RecordKey, RuntimeError> {
    let Value::Array(write) = write else {
        return Err(err());
    };
    if write.len() != 5 {
        return Err(err());
    }
    Ok(RecordKey {
        family: RecordFamily::parse(text(&write[0])?)?,
        id: text(&write[1])?.into(),
    })
}
