//! Publish committed header metadata without consuming host outbox notices.
use super::*;
use crate::records::RunStatus;
use std::time::Duration;
use tokio::sync::watch;

/// A possibly stale administrative observation. Never a receipt or lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSummary {
    /// Original execution database.
    pub owner: String,
    /// Runtime-assigned identity.
    pub run_id: RunId,
    /// Last reported logical journal bound.
    pub sequence: i64,
    /// Status at that bound.
    pub status: RunStatus,
}

impl DataStore {
    /// Advance one independent page of committed changes. Returns the number
    /// consumed, including record-only changes. Zero means caught up at this
    /// observation. Multiple publishers can safely race on the same cursor.
    ///
    /// # Errors
    /// Rejects a foreign owner or malformed page. On failure retry the same
    /// operation; a lost acknowledgment may have advanced the durable cursor.
    pub async fn publish_changes(
        &self,
        source: &ExecutionStore,
        limit: usize,
    ) -> Result<usize, StoreError> {
        self.registry.page_size(limit)?;
        let owner = self.check_source(source)?;
        let reader = owner.clone();
        let after = self
            .registry
            .connection
            .read(move |db| offset(db, &reader))
            .await
            .map_err(StoreError::from_worker)?;
        let changes = source.inspection_changes(after, None, limit).await?;
        let Some(last) = changes.last() else {
            return Ok(0);
        };
        let through = last.cursor;
        let summaries = headers(source, &changes).await?;
        self.deliver(owner, after, through, summaries).await?;
        Ok(changes.len())
    }

    async fn deliver(
        &self,
        owner: String,
        after: i64,
        through: i64,
        summaries: Vec<RunSummary>,
    ) -> Result<(), StoreError> {
        self.registry
            .connection
            .call(move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if offset(&tx, &owner)? == after {
                    for summary in summaries {
                        summary.publish(&tx)?;
                    }
                    tx.execute(
                        "INSERT INTO report_offsets(owner,through_change) VALUES(?1,?2)
                    ON CONFLICT(owner) DO UPDATE SET through_change=excluded.through_change",
                        params![owner, through],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Run in a host-owned task. Drain available pages, sleeping only when
    /// caught up. A true stop value or a dropped sender ends after the active
    /// page. No execution waits for this task.
    ///
    /// # Errors
    /// Returns invalid settings or the first delivery error. Reconnect and
    /// restart the task under host backoff; progress survives restart.
    pub async fn report_until(
        &self,
        source: &ExecutionStore,
        limit: usize,
        idle: Duration,
        mut stop: watch::Receiver<bool>,
    ) -> Result<(), StoreError> {
        if idle.is_zero() || std::time::Instant::now().checked_add(idle).is_none() {
            return Err(StoreError::Invalid);
        }
        while !*stop.borrow_and_update() && stop.has_changed().is_ok() {
            if self.publish_changes(source, limit).await? == 0 {
                tokio::select! {
                    _ = stop.changed()=>{},
                    _ = tokio::time::sleep(idle)=>{},
                }
            }
        }
        Ok(())
    }

    fn check_source(&self, source: &ExecutionStore) -> Result<String, StoreError> {
        let binding = source.binding.as_ref().ok_or(StoreError::Invalid)?;
        if binding.management != self.namespace() {
            return Err(StoreError::Conflict);
        }
        Ok(binding.owner.clone())
    }

    /// Start replaying this owner's reports from the beginning. Existing
    /// summaries remain visible and never move backwards during replay.
    ///
    /// # Errors
    /// Returns a namespace mismatch or database failure.
    pub async fn replay_reports(&self, source: &ExecutionStore) -> Result<(), StoreError> {
        let owner = self.check_source(source)?;
        self.registry
            .connection
            .call(move |db| db.execute("DELETE FROM report_offsets WHERE owner=?1", [owner]))
            .await?;
        Ok(())
    }

    /// Trusted administrative discovery in run ID order, without a snapshot.
    /// Use the last returned run as the exclusive cursor. Hosts must authorize
    /// disclosure; no payloads, inputs or executable definitions are returned.
    ///
    /// # Errors
    /// Returns invalid page bounds, corrupt reports or storage errors.
    pub async fn summaries(
        &self,
        after: Option<&RunId>,
        limit: usize,
    ) -> Result<Vec<RunSummary>, StoreError> {
        let limit = self.registry.page_size(limit)?;
        let after = after.map_or_else(String::new, ToString::to_string);
        let limits = self.config().limits.clone();
        self.registry
            .connection
            .read(move |db| {
                let mut stmt = db.prepare(
                    "SELECT owner,run_id,sequence,status FROM run_summaries
                     WHERE run_id>?1 ORDER BY run_id LIMIT ?2",
                )?;
                let mut rows = stmt.query(params![after, limit])?;
                let mut page = Vec::new();
                while let Some(row) = rows.next()? {
                    page.push(RunSummary::decode(row, &limits)?);
                }
                Ok(page)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}

#[cfg(all(test, feature = "sqlite"))]
#[tokio::test]
async fn failed_cursor_advance_rolls_back_the_summary_and_permits_retry() {
    let path = std::env::temp_dir().join(format!("htlk-report-{}.sqlite", std::process::id()));
    let data = DataStore::open_sqlite(&path, Default::default())
        .await
        .unwrap();
    let owner = "a".repeat(32);
    let summary = RunSummary {
        run_id: RunId::new(format!("run:{owner}:1"), &data.config().limits).unwrap(),
        owner: owner.clone(),
        sequence: 2,
        status: RunStatus::Running,
    };
    let send = || data.deliver(owner.clone(), 0, 1, vec![summary.clone()]);
    {
        let db = ::rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON report_offsets
            BEGIN SELECT RAISE(ABORT,'test'); END;",
        )
        .unwrap();
        assert_eq!(send().await, Err(StoreError::Database));
        assert!(data.summaries(None, 1).await.unwrap().is_empty());
        db.execute_batch("DROP TRIGGER fail").unwrap();
    }
    send().await.unwrap();
    send().await.unwrap();
    assert_eq!(data.summaries(None, 1).await.unwrap(), [summary]);
    data.close().await.unwrap();
    std::fs::remove_file(path).unwrap();
}

fn offset(db: &db::Connection, owner: &str) -> Result<i64, StoreError> {
    Ok(db
        .query_row(
            "SELECT through_change FROM report_offsets WHERE owner=?1",
            [owner],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

async fn headers(
    source: &ExecutionStore,
    changes: &[InspectionChange],
) -> Result<Vec<RunSummary>, StoreError> {
    let mut page = Vec::new();
    for row in changes.iter().filter(|c| c.key.is_none()) {
        let snapshot = source
            .open_inspection_snapshot(&row.run_id, Some(&row.position))
            .await?;
        let header = snapshot.header();
        if header.sequence != row.sequence || row.position.namespace() != source.owner() {
            return Err(StoreError::Corrupt);
        }
        page.push(RunSummary {
            owner: source.owner().to_owned(),
            run_id: row.run_id.clone(),
            sequence: row.sequence,
            status: header.status,
        });
    }
    Ok(page)
}

impl RunSummary {
    fn publish(&self, tx: &db::Transaction<'_>) -> Result<(), StoreError> {
        tx.execute(
            "INSERT INTO run_summaries(run_id,owner,sequence,status) VALUES(?1,?2,?3,?4)
            ON CONFLICT(run_id) DO UPDATE SET sequence=excluded.sequence,status=excluded.status
            WHERE run_summaries.owner=excluded.owner AND run_summaries.sequence<excluded.sequence",
            params![
                self.run_id.as_str(),
                self.owner,
                self.sequence,
                self.status.as_str()
            ],
        )?;
        let valid: bool = tx.query_row(
            "SELECT owner=?2 AND (sequence>?3 OR (sequence=?3 AND status=?4))
            FROM run_summaries WHERE ?1=run_id",
            params![
                self.run_id.as_str(),
                self.owner,
                self.sequence,
                self.status.as_str()
            ],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }

    fn decode(row: &db::Row<'_>, limits: &Limits) -> Result<Self, StoreError> {
        let owner: String = row.get(0)?;
        let run_id = RunId::new(row.get(1)?, limits).map_err(StoreError::corrupt)?;
        let sequence = row.get(2)?;
        let status = stored_status(&row.get::<_, String>(3)?)?;
        if !valid_namespace(&owner) || sequence <= 0 {
            return Err(StoreError::Corrupt);
        }
        Ok(Self {
            owner,
            run_id,
            sequence,
            status,
        })
    }
}
