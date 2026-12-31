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
        if !(1..=crate::execution::MAX_PURE_STEPS).contains(&steps.len())
            || steps
                .iter()
                .any(|step| step.next_status.is_some() || step.root.is_some())
        {
            return Err(StoreError::Invalid);
        }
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

impl PreparedBatch {
    fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
    ) -> Result<i64, StoreError> {
        let Self {
            sequence,
            observed,
            deadline,
            ..
        } = *self;
        let header = load_header(tx, lease.run_id())?;
        let now = runs::observed_time(tx, observed)?;
        check_authority(&header, lease, now)?;
        if header.sequence != sequence || header.status.is_terminal() {
            return Err(StoreError::Conflict);
        }
        if now >= deadline {
            return Err(StoreError::Deadline(FailureCode::Timeout));
        }
        artifacts::stage_blobs(tx, &self.blobs)?;
        let end = self.append(tx, lease, limits, &header, now)?;
        publish(tx, lease, end, now, self.steps.len())?;
        Ok(end)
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
            && let Some(pg) = tx.postgres()
            && let Some(end) = self.append_new(pg, tx, lease, limits, header, now)?
        {
            return Ok(end);
        }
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
        pg: &postgres::Database,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
        header: &RunHeader,
        now: i64,
    ) -> Result<Option<i64>, StoreError> {
        let run = lease.run_id().as_str();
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
            sequence = sequence.checked_add(1).ok_or(StoreError::Invalid)?;
            let event = step.event(now);
            check_journal_row(run, sequence, &event, &step.event_payload, limits)?;
            rows.push(postgres::PureRow {
                actor: event.actor.as_bytes(),
                causation: event.causation.as_bytes(),
                command: step.command_id().as_bytes(),
                payload: &step.event_payload,
            });
            inspection::project(tx, run, event.kind, &step.event_payload, limits)?;
        }
        pg.insert_pure_journal(run, self.sequence, now, &rows)?;
        Ok(Some(sequence))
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

fn publish(
    tx: &rusqlite::Transaction<'_>,
    lease: &RunLease,
    sequence: i64,
    now: i64,
    span: usize,
) -> Result<(), StoreError> {
    // Pure batches cannot change the root, status or owner. Keep the
    // final high-water marks in one run-row/index update.
    tx.execute(
        "UPDATE runs SET sequence=?2,last_time_ms=?3 WHERE run_id=?1",
        params![lease.run_id().as_str(), sequence, now],
    )?;
    // Each outbox row covers at most eight logical notices in both store
    // layouts. All rows belong to this one transaction and inspection pin.
    let mut remaining = span;
    while remaining > 0 {
        let count = remaining.min(8);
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
