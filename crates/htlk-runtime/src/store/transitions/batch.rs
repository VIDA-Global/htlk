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
    pub(crate) async fn commit_pure_batch(
        &self,
        lease: &RunLease,
        batch: PureBatch,
    ) -> Result<i64, StoreError> {
        let limits = self.config.limits.clone();
        let prepared = batch.prepare(lease, &limits)?;
        let lease = lease.clone();
        self.connection
            .write_run(lease.run_id().to_string(), move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let sequence = prepared.apply(&tx, &lease, &limits)?;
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
    if !(1..=MAX_OUTBOX_SPAN).contains(&steps.len()) {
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
    if tx.execute(
        "INSERT INTO outbox(run_id,sequence,span,pending) VALUES(?1,?2,?3,?4)",
        params![lease.run_id().as_str(), sequence, span, (1_i64 << span) - 1],
    )? != 1
    {
        return Err(StoreError::Database);
    }
    Ok(())
}
