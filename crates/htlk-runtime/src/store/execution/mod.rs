//! Bounded recovery/scheduling scans derived from authoritative records.
use super::*;

mod checkpoints;
mod deadlines;
mod receipts;
use checkpoints::record_page;
pub(crate) struct SchedulingPage {
    pub header: RunHeader,
    pub now: i64,
    pub scopes: Vec<StoredRecord>,
}

pub(crate) struct DueRuns {
    pub now: i64,
    pub runs: Vec<RunId>,
    pub next_eligible: Option<i64>,
}

#[derive(Clone, Copy)]
pub(crate) struct DeadlineObservation {
    pub sequence: i64,
    pub now: i64,
    pub next: Option<i64>,
}

pub(crate) enum DeadlineTarget {
    Run,
    Scope(String),
    Invocation(StoredRecord),
}

impl SqliteStore {
    pub(crate) async fn parked_deadline(&self, run: &RunId) -> Result<Option<i64>, StoreError> {
        let run = run.clone();
        self.connection.read(move |db| {
            Ok(db.query_row("SELECT eligible_at_ms FROM runs WHERE run_id=?1 AND status='running' AND owner IS NULL AND eligible_at_ms>0", [run.as_str()], |r| r.get(0)).optional()?)
        }).await.map_err(StoreError::from_worker)
    }
    pub(crate) async fn park_run(
        &self,
        lease: &RunLease,
        observed: i64,
        sequence: i64,
        wake_at: i64,
        command_handoff: bool,
    ) -> Result<Option<i64>, StoreError> {
        let limits = self.config.limits.clone();
        let lease = lease.clone();
        self.connection
            .write_run(lease.run_id().to_string(), move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = park_time(&tx, &lease, observed, sequence, wake_at, command_handoff)?;
                let wake_at = wake_at.max(now);
                // Native sessions may carry live provider state across waits. Do not
                // release their fence or transfer an ambiguous attempt to a new owner.
                if !command_handoff {
                    let provider_state: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM records WHERE run_id=?1 AND family='attempt')",
                        [lease.run_id.as_str()],
                        |r| r.get(0),
                    )?;
                    if provider_state {
                        return Ok(None);
                    }
                }
                let sequence = release(&tx, &lease, sequence, now, wake_at, &limits)?;
                tx.commit()?;
                Ok(Some(sequence))
            })
            .await
            .map_err(StoreError::from_worker)
    }

    pub(crate) async fn parked_at(
        &self,
        run: &RunId,
        sequence: i64,
        now: i64,
    ) -> Result<bool, StoreError> {
        let run = run.clone();
        self.connection.read(move |db| {
            Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE run_id=?1 AND status='running' AND owner IS NULL AND sequence=?2 AND eligible_at_ms>?3)", params![run.as_str(), sequence, now], |r| r.get(0))?)
        }).await.map_err(StoreError::from_worker)
    }

    pub(crate) async fn due_runs(
        &self,
        observed: i64,
        limit: usize,
        selected: Option<Vec<RunId>>,
        active: Vec<RunId>,
    ) -> Result<DueRuns, StoreError> {
        let limit = self.page_size(limit)?;
        if selected
            .as_ref()
            .is_some_and(|runs| runs.len() > limit as usize)
        {
            return Err(StoreError::Invalid);
        }
        if matches!(selected.as_deref(), Some([])) {
            return Ok(DueRuns {
                now: observed,
                runs: Vec::new(),
                next_eligible: None,
            });
        }
        let limits = self.config.limits.clone();
        self.connection
            .read(move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
                let now = runs::observed_time(&tx, observed)?;
                let result = due_page(
                    &tx,
                    now,
                    limit,
                    selected.as_deref().unwrap_or_default(),
                    &active,
                    &limits,
                )?;
                tx.commit()?;
                Ok(result)
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Observe the header, logical time and first scope page together without
    /// advancing the store clock. Acceptance still samples the authoritative clock.
    pub(crate) async fn scheduling_page(
        &self,
        run: &RunId,
        observed: i64,
        cached_sequence: Option<i64>,
    ) -> Result<SchedulingPage, StoreError> {
        let run = run.clone();
        let config = self.config.clone();
        self.connection
            .read(move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
                let header = load_header(&tx, &run)?;
                let (now, scopes) = if header.status.is_terminal() {
                    (header.last_time_ms, Vec::new())
                } else {
                    let now = runs::observed_time(&tx, observed)?;
                    let scopes = if cached_sequence == Some(header.sequence) {
                        Vec::new()
                    } else {
                        record_page(
                            &tx,
                            &run,
                            RecordFamily::Scope,
                            None,
                            config.max_page_size,
                            &config.limits,
                        )?
                    };
                    (now, scopes)
                };
                tx.commit()?;
                Ok(SchedulingPage {
                    header,
                    now,
                    scopes,
                })
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn park_time(
    tx: &rusqlite::Transaction<'_>,
    lease: &RunLease,
    observed: i64,
    sequence: i64,
    wake_at: i64,
    command_handoff: bool,
) -> Result<i64, StoreError> {
    let header = load_header(tx, &lease.run_id)?;
    let now = runs::observed_time(tx, observed)?;
    check_authority(&header, lease, now)?;
    if header.status.is_terminal() || header.sequence != sequence {
        return Err(StoreError::Conflict);
    }
    if !command_handoff && wake_at <= now {
        return Err(StoreError::Conflict);
    }
    Ok(now)
}
fn release(
    tx: &rusqlite::Transaction<'_>,
    lease: &RunLease,
    sequence: i64,
    now: i64,
    wake_at: i64,
    limits: &Limits,
) -> Result<i64, StoreError> {
    let sequence = sequence.checked_add(1).ok_or(StoreError::Invalid)?;
    tx.execute("UPDATE runs SET owner=NULL,lease_expires_ms=NULL,eligible_at_ms=?2,sequence=?3,last_time_ms=?4 WHERE run_id=?1", params![lease.run_id.as_str(), wake_at, sequence, now])?;
    let payload = lease_payload(&lease.owner, lease.fence, wake_at, limits)?;
    append_event(
        tx,
        lease.run_id.as_str(),
        sequence,
        EventMeta {
            kind: "ownership_parked",
            actor: &lease.owner,
            timestamp: now,
            causation: "ownership",
            command: None,
        },
        &payload,
        limits,
    )?;
    Ok(sequence)
}
fn due_page(
    tx: &rusqlite::Transaction<'_>,
    now: i64,
    limit: i64,
    selected: &[RunId],
    active: &[RunId],
    limits: &Limits,
) -> Result<DueRuns, StoreError> {
    let selected: Vec<_> = selected.iter().map(RunId::as_str).collect();
    let active: Vec<_> = active.iter().map(RunId::as_str).collect();
    let mut sql = String::from("SELECT run_id,eligible_at_ms FROM runs WHERE status='running'");
    let mut parameters: Vec<&dyn rusqlite::ToSql> = vec![&limit];
    filter_runs(&mut sql, &mut parameters, " AND run_id IN (", &selected);
    filter_runs(&mut sql, &mut parameters, " AND run_id NOT IN (", &active);
    sql.push_str(" ORDER BY eligible_at_ms,run_id LIMIT ?1");
    let mut statement = tx.prepare(&sql)?;
    let mut rows = statement.query(parameters.as_slice())?;
    collect_due(&mut rows, now, limits)
}

fn collect_due(
    rows: &mut rusqlite::Rows<'_>,
    now: i64,
    limits: &Limits,
) -> Result<DueRuns, StoreError> {
    let mut result = DueRuns {
        now,
        runs: Vec::new(),
        next_eligible: None,
    };
    let mut bytes = 0usize;
    while let Some(row) = rows.next()? {
        let eligible: i64 = row.get(1)?;
        if eligible > now {
            result.next_eligible = Some(eligible);
            break;
        }
        let id = transitions::text(row, 0, limits)?;
        bytes = bytes.checked_add(id.len() + 1).ok_or(StoreError::Invalid)?;
        if bytes > limits.max_document_bytes {
            break;
        }
        result
            .runs
            .push(RunId::new(id, limits).map_err(|_| StoreError::Corrupt)?);
    }
    Ok(result)
}
fn filter_runs<'a>(
    sql: &mut String,
    parameters: &mut Vec<&'a dyn rusqlite::ToSql>,
    predicate: &str,
    ids: &'a [&str],
) {
    if ids.is_empty() {
        return;
    }
    sql.push_str(predicate);
    for (index, run) in ids.iter().enumerate() {
        use std::fmt::Write;
        if index > 0 {
            sql.push(',');
        }
        write!(sql, "?{}", parameters.len() + 1).expect("string format");
        parameters.push(run);
    }
    sql.push(')');
}
#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;

    #[actix::test]
    async fn scheduling_observation_does_not_publish_a_clock_write() {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        let run = RunId::new("schedule".into(), &Limits::default()).unwrap();
        let root = ScopeInstanceId::root(&run, &Limits::default())
            .unwrap()
            .to_string();
        store.connection.call::<_, StoreError>(move |db| {
            db.execute("INSERT INTO runs(run_id,fingerprint,root_scope,status,sequence,fence,last_time_ms) VALUES('schedule',?1,?2,'running',1,0,10)", params![Digest::from_bytes([1; 32]).to_string(), root])?;
            Ok(())
        }).await.unwrap();
        let first = store.scheduling_page(&run, 100, None).await.unwrap();
        assert_eq!(first.now, 100);
        assert_eq!(first.header.sequence, 1);
        let second = store.scheduling_page(&run, 5, None).await.unwrap();
        assert_eq!(second.now, 10);
    }

    #[actix::test]
    async fn expiry_and_runnable_lookups_use_bounded_indexes() {
        let store = Store::in_memory(StoreConfig::default()).await.unwrap();
        store.connection.call::<_, StoreError>(|db| {
            for (sql, index) in [
                ("EXPLAIN QUERY PLAN SELECT final,payload FROM records WHERE family='tombstone' AND record_id=?1", "artifact_tombstones_by_id"),
                ("EXPLAIN QUERY PLAN SELECT run_id FROM runs WHERE status='running' AND run_id>?1 ORDER BY run_id LIMIT 64", "running_run_ids"),
            ] {
                let plan: String = db.query_row(sql, ["sentinel"], |row| row.get(3))?;
                assert!(plan.contains("SEARCH") && plan.contains(index), "{plan}");
            }
            Ok(())
        }).await.unwrap();
    }
}
