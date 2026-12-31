//! Bounded journal pages and independently acknowledged outbox hints.
use super::*;

impl SqliteStore {
    /// Reads a bounded journal page after an exclusive sequence cursor. A page may
    /// contain fewer than the requested rows to respect the aggregate byte budget.
    /// Continue from its last sequence. This never executes external operations.
    ///
    /// # Errors
    /// Returns invalid cursor/page size, corrupt records or SQLite failures.
    pub async fn journal(
        &self,
        run: &RunId,
        after: i64,
        page_size: usize,
    ) -> Result<Vec<JournalEntry>, StoreError> {
        self.journal_until(run, after, i64::MAX, page_size).await
    }

    pub(in crate::store) async fn journal_until(
        &self,
        run: &RunId,
        after: i64,
        through: i64,
        page_size: usize,
    ) -> Result<Vec<JournalEntry>, StoreError> {
        let count = self.page_size(page_size)?;
        if after < 0 {
            return Err(StoreError::Invalid);
        }
        let (run, limits) = (run.clone(), self.config.limits.clone());
        self.connection
            .read(move |db| {
                let mut statement = db.prepare(JOURNAL)?;
                let mut rows = statement.query(params![run.as_str(), after, count, through])?;
                journal_page(&mut rows, &run, &limits)
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Lists bounded pending delivery hints. Repeated reads intentionally return
    /// the same hints until their delivery is acknowledged.
    ///
    /// # Errors
    /// Returns invalid page size, corrupt IDs or SQLite failure.
    pub async fn pending_outbox(&self, page_size: usize) -> Result<Vec<OutboxNotice>, StoreError> {
        let count = self.page_size(page_size)?;
        let limits = self.config.limits.clone();
        self.connection
            .read(move |db| -> Result<Vec<OutboxNotice>, StoreError> {
                let mut statement = db.prepare(OUTBOX)?;
                let mut rows = statement.query([count])?;
                let mut result = Vec::new();
                let mut bytes = 1usize;
                while let Some(row) = rows.next()? {
                    let (run, range) = notice_range(row, &limits)?;
                    if !append_notices(&mut result, &mut bytes, &run, range, page_size, &limits)? {
                        break;
                    }
                }
                Ok(result)
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Idempotently acknowledges notification delivery. This changes no run state
    /// or journal outcome and grants no graph-execution authority.
    ///
    /// # Errors
    /// Returns an unknown notice or SQLite failure.
    pub async fn acknowledge(&self, notice: &OutboxNotice) -> Result<(), StoreError> {
        let notice = notice.clone();
        self.connection
            .write_run(
                notice.run_id.to_string(),
                move |db| -> Result<(), StoreError> {
                    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    clear_notice(&tx, &notice)?;
                    tx.commit()?;
                    Ok(())
                },
            )
            .await
            .map_err(StoreError::from_worker)
    }
}

const JOURNAL: &str = "SELECT sequence,event_type,record_version,actor,timestamp_ms,causation,command_id,payload FROM journal WHERE run_id=?1 AND sequence>?2 AND sequence<=?4 ORDER BY sequence LIMIT ?3";
const OUTBOX: &str = "SELECT run_id,sequence,span,pending FROM outbox WHERE pending<>0 ORDER BY run_id,sequence LIMIT ?1";

fn journal_page(
    rows: &mut rusqlite::Rows<'_>,
    run: &RunId,
    limits: &Limits,
) -> Result<Vec<JournalEntry>, StoreError> {
    let mut result = Vec::new();
    let mut bytes = 0usize;
    while let Some(row) = rows.next()? {
        let raw = payload(row, limits)?;
        let details = Details::read(row, limits)?;
        let size = details.size(run, raw, limits)?;
        if bytes
            .checked_add(size)
            .is_none_or(|n| n > limits.max_document_bytes)
        {
            if result.is_empty() {
                return Err(StoreError::Invalid);
            } else {
                break;
            }
        }
        bytes += size;
        result.push(details.entry(run, raw, limits)?);
    }
    Ok(result)
}

fn pending_range(
    tx: &rusqlite::Transaction<'_>,
    notice: &OutboxNotice,
) -> Result<(i64, OutboxRange), StoreError> {
    let (end,span,pending) = tx.query_row(
                    "SELECT sequence,span,pending FROM outbox WHERE run_id=?1 AND sequence>=?2 ORDER BY sequence LIMIT 1",
                    params![notice.run_id.as_str(), notice.sequence],
                    |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
                ).optional()?.ok_or(StoreError::Missing)?;
    let range = outbox_range(end, span, pending)?;
    if notice.sequence < range.first {
        return Err(StoreError::Missing);
    }
    Ok((end, range))
}

fn clear_notice(tx: &rusqlite::Transaction<'_>, notice: &OutboxNotice) -> Result<(), StoreError> {
    let (end, range) = pending_range(tx, notice)?;
    let pending = range.pending;
    let next = pending & !(1 << (notice.sequence - range.first));
    if next != pending
        && tx.execute(
            "UPDATE outbox SET pending=?3 WHERE run_id=?1 AND sequence=?2",
            params![notice.run_id.as_str(), end, next],
        )? != 1
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

fn notice_range(
    row: &rusqlite::Row<'_>,
    limits: &Limits,
) -> Result<(RunId, OutboxRange), StoreError> {
    let run = RunId::new(text(row, 0, limits)?, limits).map_err(StoreError::corrupt)?;
    let range = outbox_range(row.get(1)?, row.get(2)?, row.get(3)?)?;
    Ok((run, range))
}

fn append_notices(
    result: &mut Vec<OutboxNotice>,
    bytes: &mut usize,
    run: &RunId,
    range: OutboxRange,
    count: usize,
    limits: &Limits,
) -> Result<bool, StoreError> {
    for offset in 0..range.span {
        if range.pending & (1 << offset) == 0 {
            continue;
        }
        let sequence = range.first + offset;
        let size = cbor::encode(
            &Value::Array(vec![Value::Text(run.to_string()), Value::Integer(sequence)]),
            limits,
        )?
        .len();
        let header_growth = page_header(result.len() + 1) - page_header(result.len());
        if bytes
            .checked_add(size)
            .and_then(|n| n.checked_add(header_growth))
            .is_none_or(|n| n > limits.max_document_bytes)
        {
            return if result.is_empty() {
                Err(StoreError::Invalid)
            } else {
                Ok(false)
            };
        }
        *bytes += size + header_growth;
        result.push(OutboxNotice {
            run_id: run.clone(),
            sequence,
        });
        if result.len() == count {
            return Ok(false);
        }
    }
    Ok(true)
}

struct OutboxRange {
    first: i64,
    span: i64,
    pending: i64,
}

fn outbox_range(end: i64, span: i64, pending: i64) -> Result<OutboxRange, StoreError> {
    if !(1..=MAX_OUTBOX_SPAN as i64).contains(&span)
        || end < span
        || pending < 0
        || pending >= 1 << span
    {
        return Err(StoreError::Corrupt);
    }
    Ok(OutboxRange {
        first: end - span + 1,
        span,
        pending,
    })
}

// Pure acceptance predicates are evaluated at the transaction's authoritative
// time, even if proposal construction checked an earlier clock observation.
// Pages are bounded to u16 rows by StoreConfig validation.
fn page_header(count: usize) -> usize {
    if count < 24 {
        1
    } else if count < 256 {
        2
    } else {
        3
    }
}

fn payload<'a>(row: &'a rusqlite::Row<'_>, limits: &Limits) -> Result<&'a [u8], StoreError> {
    if text(row, 2, limits)? != "0.1" {
        return Err(StoreError::Corrupt);
    }
    let raw = row.get_ref(7)?.as_blob().map_err(StoreError::corrupt)?;
    if raw.len() > limits.max_document_bytes {
        return Err(StoreError::Invalid);
    }
    Ok(raw)
}

struct Details {
    actor: String,
    causation: String,
    command_id: Option<String>,
    kind: String,
    event: JournalEvent,
    sequence: i64,
    timestamp_ms: i64,
}

impl Details {
    fn read(row: &rusqlite::Row<'_>, limits: &Limits) -> Result<Self, StoreError> {
        let actor = text(row, 3, limits)?;
        let causation = text(row, 5, limits)?;
        let command_id = if matches!(row.get_ref(6)?, rusqlite::types::ValueRef::Null) {
            None
        } else {
            Some(text(row, 6, limits)?)
        };
        let kind = text(row, 1, limits)?;
        let event = JournalEvent::parse(&kind)?;
        let sequence: i64 = row.get(0)?;
        let timestamp_ms: i64 = row.get(4)?;
        Ok(Self {
            actor,
            causation,
            command_id,
            kind,
            event,
            sequence,
            timestamp_ms,
        })
    }

    fn size(&self, run: &RunId, raw: &[u8], limits: &Limits) -> Result<usize, StoreError> {
        let Self {
            actor,
            causation,
            command_id,
            kind,
            sequence,
            timestamp_ms,
            ..
        } = self;
        let (sequence, timestamp_ms) = (*sequence, *timestamp_ms);
        if sequence < 1 || timestamp_ms < 0 {
            return Err(StoreError::Corrupt);
        }
        let metadata = EventMeta {
            kind,
            actor,
            timestamp: timestamp_ms,
            causation,
            command: command_id.as_deref(),
        };
        let size =
            cbor::encode(&event_value(run.as_str(), sequence, &metadata, raw), limits)?.len();
        Ok(size)
    }

    fn entry(self, run: &RunId, raw: &[u8], limits: &Limits) -> Result<JournalEntry, StoreError> {
        let Self {
            actor,
            causation,
            command_id,
            event,
            sequence,
            timestamp_ms,
            ..
        } = self;
        Ok(JournalEntry {
            run_id: run.clone(),
            sequence,
            event,
            record_version: "0.1",
            actor,
            timestamp_ms,
            causation,
            command_id,
            payload: decode_stored(raw, limits)?,
        })
    }
}
