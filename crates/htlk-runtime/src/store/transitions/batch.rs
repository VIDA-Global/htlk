//! One fenced publication for a sequence of pure transitions.
use super::*;

pub(crate) struct PureBatch {
    pub sequence: i64,
    pub observed: i64,
    pub deadline: i64,
    pub steps: Vec<Transition>,
    pub blobs: Vec<PreparedArtifact>,
}

impl SqliteStore {
    #[cfg(test)]
    pub(crate) async fn commit_pure_batch(
        &self,
        lease: &RunLease,
        batch: PureBatch,
    ) -> Result<i64, StoreError> {
        self.commit_metered_batch(lease, batch, None).await
    }

    pub(crate) async fn commit_metered_batch(
        &self,
        lease: &RunLease,
        batch: PureBatch,
        deadline: Option<std::time::Instant>,
    ) -> Result<i64, StoreError> {
        let limits = self.config.limits.clone();
        let prepared = batch.prepare(lease, &limits)?;
        let lease = lease.clone();
        self.connection
            .write_run(lease.run_id().to_string(), move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                check_processing(deadline)?;
                let sequence = prepared.apply(&tx, &lease, &limits)?;
                check_processing(deadline)?;
                tx.commit()?;
                Ok(sequence)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}

struct PreparedBatch {
    sequence: i64,
    observed: i64,
    deadline: i64,
    steps: Vec<PreparedTransition>,
    blobs: Vec<PreparedArtifact>,
}

impl PureBatch {
    fn prepare(self, lease: &RunLease, limits: &Limits) -> Result<PreparedBatch, StoreError> {
        let Self {
            sequence,
            observed,
            deadline,
            steps,
            mut blobs,
        } = self;
        timestamp(observed)?;
        check_boundaries(&steps)?;
        let prepared: Vec<_> = steps
            .into_iter()
            .map(|step| PreparedTransition::new(lease, step, limits))
            .collect::<Result<_, _>>()?;
        let observed = prepared.iter().fold(observed, |time, step| {
            time.max(step.transition.context.timestamp_ms)
        });
        artifacts::prepare_blobs(&mut blobs, limits)?;
        Ok(PreparedBatch {
            sequence,
            observed,
            deadline,
            steps: prepared,
            blobs,
        })
    }
}

// Nothing may follow a terminal decision. Root replacement, cancellation and
// external work have independent publication barriers.
fn check_boundaries(steps: &[Transition]) -> Result<(), StoreError> {
    if !(1..=crate::execution::MAX_PURE_STEPS).contains(&steps.len()) {
        return Err(StoreError::Invalid);
    }
    for (index, step) in steps.iter().enumerate() {
        if step.root.is_some() {
            return Err(StoreError::Invalid);
        }
        if let Some(status) = step.next_status
            && (index + 1 != steps.len()
                || !matches!(status, RunStatus::Succeeded | RunStatus::Failed))
        {
            return Err(StoreError::Invalid);
        }
    }
    Ok(())
}

impl PreparedBatch {
    fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
    ) -> Result<i64, StoreError> {
        let header = load_header(tx, lease.run_id())?;
        let now = runs::observed_time(tx, self.observed.max(header.last_time_ms))?;
        check_authority(&header, lease, now)?;
        let status = self.validate(&header, now)?;
        artifacts::stage_blobs(tx, &self.blobs)?;
        let end = self.append(tx, lease, limits, &header, now)?;
        publish(tx, lease, end, now, self.steps.len(), status)?;
        Ok(end)
    }

    fn validate(&self, header: &RunHeader, now: i64) -> Result<RunStatus, StoreError> {
        if header.sequence != self.sequence || header.status.is_terminal() {
            return Err(StoreError::Conflict);
        }
        if now >= self.deadline {
            return Err(StoreError::Deadline(FailureCode::Timeout));
        }
        self.final_status(header)
    }

    fn final_status(&self, header: &RunHeader) -> Result<RunStatus, StoreError> {
        let last = &self.steps.last().ok_or(StoreError::Invalid)?.transition;
        let Some(status) = last.next_status else {
            return Ok(header.status);
        };
        let root = header.root_scope.to_string();
        let expected = Value::Text(status.as_str().into());
        if !last.writes.iter().any(|w| {
            w.key.family == RecordFamily::Scope
                && w.key.id == root
                && w.final_record
                && matches!(&w.payload, Value::Map(m) if m.get("status")==Some(&expected))
        }) {
            return Err(StoreError::Invalid);
        }
        Ok(status)
    }

    fn append(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
        header: &RunHeader,
        now: i64,
    ) -> Result<i64, StoreError> {
        #[cfg(feature = "postgres")]
        if self.steps.len() > 1
            && self
                .steps
                .last()
                .is_some_and(|step| step.transition.next_status.is_none())
            && let Some(end) = self.append_new(tx, lease, limits, header, now)?
        {
            return Ok(end);
        }
        self.append_sequential(tx, lease, limits, header, now)
    }

    fn append_sequential(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
        header: &RunHeader,
        now: i64,
    ) -> Result<i64, StoreError> {
        let mut sequence = self.sequence;
        for transition in &self.steps {
            if transition.receipt(tx, lease, limits)?.is_some() {
                return Err(StoreError::Conflict);
            }
            transition.check_header(header)?;
            transition.apply_records(tx, lease, now, limits)?;
            sequence = sequence.checked_add(1).ok_or(StoreError::Invalid)?;
            append_journal(
                tx,
                (lease.run_id().as_str(), sequence),
                transition.event(now),
                &transition.event_payload,
                limits,
                true,
            )?;
        }
        Ok(sequence)
    }

    #[cfg(feature = "postgres")]
    fn append_new(
        &self,

        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
        header: &RunHeader,
        now: i64,
    ) -> Result<Option<i64>, StoreError> {
        let run = lease.run_id().as_str();
        let Some(pg) = self.fresh_journal(tx, run)? else {
            return Ok(None);
        };
        let mut rows = Vec::with_capacity(self.steps.len());
        let mut sequence = self.sequence;
        let mut staged = 0;
        for (index, step) in self.steps.iter().enumerate() {
            step.check_header(header)?;
            if staged == 0 {
                staged = group_checkpoints(pg, run, &self.steps[index..], header, now, limits)?;
            }
            if staged == 0 {
                step.apply_records(tx, lease, now, limits)?;
            } else {
                // The ordered reducer has checked every revision, producer
                // manifest, parent and retention dependency in this group.
                staged -= 1;
            }
            rows.push(step.project_row(tx, run, &mut sequence, now, limits)?);
        }
        pg.insert_pure_journal(run, self.sequence, now, &rows)?;
        Ok(Some(sequence))
    }

    #[cfg(feature = "postgres")]
    fn fresh_journal<'a>(
        &self,
        tx: &'a rusqlite::Transaction<'_>,
        run: &str,
    ) -> Result<Option<&'a postgres::Database>, StoreError> {
        let Some(pg) = tx.postgres() else {
            return Ok(None);
        };
        let commands: Vec<_> = self
            .steps
            .iter()
            .map(|s| s.command_id().as_bytes())
            .collect();
        // Conflicts (including within this proposal) retain their exact error
        // ordering and rollback behavior on the single-event path.
        if commands.iter().collect::<BTreeSet<_>>().len() != commands.len()
            || pg.has_receipts(run, &commands)?
        {
            return Ok(None);
        }
        Ok(Some(pg))
    }
}

#[cfg(feature = "postgres")]
fn group_checkpoints(
    pg: &postgres::Database,
    run: &str,
    steps: &[PreparedTransition],
    header: &RunHeader,
    now: i64,
    limits: &Limits,
) -> Result<usize, StoreError> {
    let end = group_prefix(steps, header, now);
    if end == 0 {
        return Ok(0);
    }
    let mut group = artifacts::OutputGroup::default();
    for step in &steps[..end] {
        if group.add(&step.transition.writes, limits).is_none() {
            return Ok(0);
        }
    }
    if !pg.check_dependencies(&group)? {
        return Ok(0);
    }
    let writes = steps[..end].iter().flat_map(|s| {
        s.transition
            .writes
            .iter()
            .zip(s.writes.iter().map(Vec::as_slice))
    });
    Ok(if pg.publish_checkpoints(run, writes)? {
        pg.publish_slots(run, &group)?;
        end
    } else {
        0
    })
}

#[cfg(feature = "postgres")]
fn group_prefix(steps: &[PreparedTransition], header: &RunHeader, now: i64) -> usize {
    // Never let a producer check observe the future. In particular, the
    // artifact it publishes must see exactly its own invocation revision.
    let mut count = 0;
    let mut bytes = 0usize;
    let mut end = 0;
    for step in steps {
        if step.transition.writes.len() > 256 - count || step.check_header(header).is_err() {
            break;
        }
        for (w, payload) in step.transition.writes.iter().zip(&step.writes) {
            bytes = bytes
                .saturating_add(w.key.id.len())
                .saturating_add(payload.len());
        }
        if bytes > 2 * 1024 * 1024
            || !step.transition.writes.iter().all(|w| {
                matches!(
                    w.key.family,
                    RecordFamily::Guard
                        | RecordFamily::Binding
                        | RecordFamily::Scope
                        | RecordFamily::Invocation
                        | RecordFamily::Usage
                        | RecordFamily::Reservation
                        | RecordFamily::Observation
                        | RecordFamily::Artifact
                ) && check_acceptance_deadline(w, now).is_ok()
            })
        {
            break;
        }
        count += step.transition.writes.len();
        end += 1;
    }
    if count < 2 {
        0
    } else {
        end
    }
}

fn publish(
    tx: &rusqlite::Transaction<'_>,
    lease: &RunLease,
    sequence: i64,
    now: i64,
    span: usize,
    status: RunStatus,
) -> Result<(), StoreError> {
    // Pure batches cannot change the root or owner. Keep the
    // final high-water marks in one run-row/index update.
    tx.execute(
        "UPDATE runs SET sequence=?2,last_time_ms=?3,status=?4 WHERE run_id=?1",
        params![lease.run_id().as_str(), sequence, now, status.as_str()],
    )?;
    // Each outbox row covers at most eight logical notices in both store
    // layouts. All rows belong to this one transaction and inspection pin.
    let mut remaining = span;
    while remaining > 0 {
        let count = remaining.min(MAX_OUTBOX_SPAN);
        remaining -= count;
        let end = sequence - i64::try_from(remaining).map_err(StoreError::invalid)?;
        if tx.execute(
            "INSERT INTO outbox(run_id,sequence,span,pending) VALUES(?1,?2,?3,?4)",
            params![lease.run_id().as_str(), end, count, (1_i64 << count) - 1],
        )? != 1
        {
            return Err(StoreError::Database);
        }
    }
    Ok(())
}

#[cfg(feature = "postgres")]
impl PreparedTransition {
    fn project_row(
        &self,
        tx: &rusqlite::Transaction<'_>,
        run: &str,
        sequence: &mut i64,
        now: i64,
        limits: &Limits,
    ) -> Result<postgres::PureRow<'_>, StoreError> {
        *sequence = sequence.checked_add(1).ok_or(StoreError::Invalid)?;
        let event = self.event(now);
        check_journal_row(run, *sequence, &event, &self.event_payload, limits)?;
        let row = postgres::PureRow {
            actor: event.actor.as_bytes(),
            causation: event.causation.as_bytes(),
            command: self.command_id().as_bytes(),
            payload: &self.event_payload,
        };
        inspection::project(tx, run, event.kind, &self.event_payload, limits)?;
        Ok(row)
    }
}
