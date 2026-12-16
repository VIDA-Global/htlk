//! Recover an accepted response only under the current fence and sequence.
use super::*;
impl SqliteStore {
    pub(crate) async fn commit_graph_response(
        &self,
        lease: &RunLease,
        request: GraphResponseCommit,
        clock: std::sync::Arc<dyn crate::clock::CoordinatorClock>,
    ) -> Result<CommitReceipt, StoreError> {
        let limits = self.config.limits.clone();
        let lease = lease.clone();
        let mut request = request;
        let first = request
            .first
            .take()
            .map(|(deadline, transition)| {
                Ok::<_, StoreError>((
                    deadline,
                    PreparedTransition::new(&lease, transition, &limits)?,
                ))
            })
            .transpose()?;
        self.connection
            .write_run(lease.run_id().to_string(), move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let (header, now) = request.authorize(&tx, &lease, clock.as_ref())?;
                let receipt = if let Some(receipt) = request.previous(&tx, &lease, &limits)? {
                    receipt
                } else {
                    let prepared = first_response(first, &header, now)?;
                    prepared.apply_at_sequence(
                        &tx,
                        &lease,
                        &limits,
                        Some(request.sequence),
                        false,
                    )?
                };
                tx.commit()?;
                Ok(receipt)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
impl GraphResponseCommit {
    fn authorize(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        clock: &dyn crate::clock::CoordinatorClock,
    ) -> Result<(RunHeader, i64), StoreError> {
        let namespace: String = tx.query_row(
            "SELECT namespace FROM runtime_identity WHERE singleton=1",
            [],
            |row| row.get(0),
        )?;
        if namespace != self.namespace {
            return Err(StoreError::Invalid);
        }
        let header = load_header(tx, lease.run_id())?;
        let now = runs::observed_time(tx, clock.now_ms().map_err(|_| StoreError::Invalid)?)?;
        check_authority(&header, lease, now)?;
        // Covers the exact checkpoints used by preparation and policy, including
        // response labels, active ancestry and the outstanding reservation.
        if header.sequence != self.sequence {
            return Err(StoreError::Conflict);
        }
        Ok((header, now))
    }
    fn previous(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
    ) -> Result<Option<CommitReceipt>, StoreError> {
        let existing = tx.query_row(
                "SELECT payload,final FROM records WHERE run_id=?1 AND family='response' AND record_id=?2",
                params![lease.run_id().as_str(), self.attempt.to_string()],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, bool>(1)?)),
            ).optional()?;
        let Some((bytes, final_record)) = existing else {
            return Ok(None);
        };
        self.check_response(&bytes, final_record, limits)?;
        let sequence = tx.query_row(
            "SELECT sequence FROM commands WHERE run_id=?1 AND command_id=?2",
            params![
                lease.run_id().as_str(),
                format!("recover-response:{}", self.attempt)
            ],
            |row| row.get(0),
        )?;
        Ok(Some(CommitReceipt { sequence }))
    }
    fn check_response(
        &self,
        bytes: &[u8],
        final_record: bool,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Value::Map(response) = decode_stored(bytes, limits)? else {
            return Err(StoreError::Corrupt);
        };
        if !final_record {
            return Err(StoreError::Corrupt);
        }
        if response.get("host_recovery_digest")
            != Some(&Value::Text(self.response_digest.to_string()))
        {
            return Err(StoreError::IdempotencyConflict);
        }
        Ok(())
    }
}

fn first_response(
    first: Option<(i64, PreparedTransition)>,
    header: &RunHeader,
    now: i64,
) -> Result<PreparedTransition, StoreError> {
    if header.status.is_terminal() {
        return Err(StoreError::Terminal);
    }
    let (deadline, mut prepared) = first.ok_or(StoreError::Conflict)?;
    if now >= deadline {
        return Err(StoreError::Deadline(FailureCode::Timeout));
    }
    prepared.transition.context.timestamp_ms = now;
    Ok(prepared)
}
