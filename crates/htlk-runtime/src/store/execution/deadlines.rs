//! Resolve the first due target in the same snapshot as the sequence check.
use super::*;
impl SqliteStore {
    /// Reuse the last deadline reduction only while its sequence is still current
    /// and no deadline could be due. Select due targets in the same snapshot.
    pub(crate) async fn deadlines(
        &self,
        run: &RunId,
        observed: i64,
        cached: Option<DeadlineObservation>,
    ) -> Result<(DeadlineObservation, Option<DeadlineTarget>), StoreError> {
        let run = run.clone();
        let limits = self.config.limits.clone();
        self.connection
            .read(move |db| {
                let tx = db.transaction()?;
                let (result, target) = observe(&tx, &run, observed, cached, &limits)?;
                tx.commit()?;
                Ok((result, target))
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn observe(
    tx: &rusqlite::Transaction<'_>,
    run: &RunId,
    observed: i64,
    cached: Option<DeadlineObservation>,
    limits: &Limits,
) -> Result<(DeadlineObservation, Option<DeadlineTarget>), StoreError> {
    let (sequence, running): (i64, bool) = tx.query_row(
        "SELECT sequence,status='running' FROM runs WHERE run_id=?1",
        [run.as_str()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let now = if running {
        runs::observed_time(tx, observed)?
    } else {
        observed
    };
    let mut result = DeadlineObservation {
        sequence,
        now,
        next: None,
    };
    if !running {
        return Ok((result, None));
    }
    if let Some(old) =
        cached.filter(|old| old.sequence == sequence && old.next.is_none_or(|next| next > now))
    {
        result.next = old.next;
        return Ok((result, None));
    }
    let target = result.scan(tx, run, limits)?;
    Ok((result, target))
}
impl DeadlineObservation {
    fn scan(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        run: &RunId,
        limits: &Limits,
    ) -> Result<Option<DeadlineTarget>, StoreError> {
        let mut statement = tx.prepare("SELECT family,record_id,revision,payload FROM records WHERE run_id=?1 AND ((family='usage' AND record_id='run') OR (family IN ('scope','invocation') AND final=0)) ORDER BY family DESC,record_id")?;
        let mut rows = statement.query([run.as_str()])?;
        while let Some(row) = rows.next()? {
            let raw = row.get_ref(3)?.as_blob().map_err(|_| StoreError::Corrupt)?;
            let payload = transitions::decode_stored(raw, limits)?;
            let Value::Map(fields) = &payload else {
                return Err(StoreError::Corrupt);
            };
            let Some(Value::Integer(at)) = fields.get("deadline_ms") else {
                continue;
            };
            self.next = Some(self.next.map_or(*at, |old| old.min(*at)));
            if *at <= self.now {
                return target(row, payload, limits).map(Some);
            }
        }
        Ok(None)
    }
}
fn target(
    row: &rusqlite::Row<'_>,
    payload: Value,
    limits: &Limits,
) -> Result<DeadlineTarget, StoreError> {
    let family = transitions::text(row, 0, limits)?;
    Ok(match family.as_str() {
        "usage" => DeadlineTarget::Run,
        "scope" => DeadlineTarget::Scope(transitions::text(row, 1, limits)?),
        "invocation" => DeadlineTarget::Invocation(StoredRecord {
            key: RecordKey {
                family: RecordFamily::Invocation,
                id: transitions::text(row, 1, limits)?,
            },
            revision: row.get(2)?,
            final_record: false,
            payload,
        }),
        _ => return Err(StoreError::Corrupt),
    })
}
