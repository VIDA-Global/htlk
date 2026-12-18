//! Fenced ownership acquisition and renewal within the run write transaction.
use super::*;

impl Store {
    /// Acquires an unowned or expired run with a strictly higher fence. Owner names
    /// must identify coordinator instances, not reusable user/session identities.
    /// Time is clamped to the last committed coordinator timestamp.
    ///
    /// # Errors
    /// Returns active ownership, terminal run, invalid time or database failures.
    pub async fn acquire(
        &self,
        run: &RunId,
        owner: String,
        now_ms: i64,
        expires_at_ms: i64,
    ) -> Result<RunLease, StoreError> {
        self.acquire_inner(run, owner, now_ms, expires_at_ms, Acquisition::Authority)
            .await
    }

    pub(crate) async fn acquire_inner(
        &self,
        run: &RunId,
        owner: String,
        now_ms: i64,
        expires_at_ms: i64,
        acquisition: Acquisition,
    ) -> Result<RunLease, StoreError> {
        check_lease_times(now_ms, expires_at_ms)?;
        self.check_text(&owner)?;
        let limits = self.config.limits.clone();
        let run = run.clone();
        let request = Claim {
            run,
            owner,
            now_ms,
            expires_at_ms,
            acquisition,
            limits,
        };
        self.connection
            .write_run(request.run.to_string(), move |db| request.apply(db))
            .await
            .map_err(StoreError::from_worker)
    }

    /// Extends current ownership without changing its fence. Expired or superseded
    /// owners cannot renew; reacquisition requires a new fence.
    ///
    /// # Errors
    /// Returns stale authority, terminal run, invalid time or database failures.
    pub async fn renew(
        &self,
        lease: &RunLease,
        now_ms: i64,
        expires_at_ms: i64,
    ) -> Result<(), StoreError> {
        check_lease_times(now_ms, expires_at_ms)?;
        self.renew_inner(lease, now_ms, Renewal::Expiry(expires_at_ms))
            .await
    }

    pub(crate) async fn renew_for(
        &self,
        lease: &RunLease,
        observed: i64,
        duration: i64,
    ) -> Result<(), StoreError> {
        timestamp(observed)?;
        self.renew_inner(lease, observed, Renewal::Duration(duration))
            .await
    }

    async fn renew_inner(
        &self,
        lease: &RunLease,
        now_ms: i64,
        renewal: Renewal,
    ) -> Result<(), StoreError> {
        let limits = self.config.limits.clone();
        let lease = lease.clone();
        self.connection.write_run(lease.run_id().to_string(), move |db| -> Result<(), StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let header = load_header(&tx, &lease.run_id)?;
let (now,expires_at_ms)=renewal.window(&tx,now_ms,&header,&lease)?;
            let sequence = header.sequence.checked_add(1).ok_or(StoreError::Invalid)?;
            tx.execute("UPDATE runs SET lease_expires_ms=?2,eligible_at_ms=?2,sequence=?3,last_time_ms=?4 WHERE run_id=?1", params![lease.run_id.as_str(), expires_at_ms, sequence, now])?;
            let payload = lease_payload(&lease.owner, lease.fence, expires_at_ms, &limits)?;
            append_event(&tx, lease.run_id.as_str(), sequence, EventMeta { kind: "ownership_renewed", actor: &lease.owner, timestamp: now, causation: "ownership", command: None }, &payload, &limits)?;
            tx.commit()?;
            Ok(())
        }).await.map_err(StoreError::from_worker)
    }
}

impl Renewal {
    fn window(
        self,
        tx: &rusqlite::Transaction<'_>,
        now_ms: i64,
        header: &RunHeader,
        lease: &RunLease,
    ) -> Result<(i64, i64), StoreError> {
        let (now, expires_at_ms) = match self {
            Renewal::Expiry(expiry) => (now_ms.max(header.last_time_ms), expiry),
            Renewal::Duration(duration) => {
                let now = runs::observed_time(tx, now_ms)?.max(header.last_time_ms);
                (now, now.saturating_add(duration))
            },
        };
        check_authority(header, lease, now)?;
        if header.status.is_terminal() {
            return Err(StoreError::Terminal);
        }
        if expires_at_ms <= now || header.expires_at_ms.is_some_and(|old| expires_at_ms < old) {
            return Err(StoreError::Invalid);
        }
        Ok((now, expires_at_ms))
    }
}

struct Claim {
    run: RunId,
    owner: String,
    now_ms: i64,
    expires_at_ms: i64,
    acquisition: Acquisition,
    limits: Limits,
}

impl Claim {
    fn apply(self, db: &mut rusqlite::Connection) -> Result<RunLease, StoreError> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let header = load_header(&tx, &self.run)?;
        let now = self.validate(&tx, &header)?;
        let fence = header.fence.checked_add(1).ok_or(StoreError::Invalid)?;
        let sequence = header.sequence.checked_add(1).ok_or(StoreError::Invalid)?;
        self.assign(&tx, now, fence, sequence)?;
        let Self {
            run,
            owner,
            limits,
            expires_at_ms,
            ..
        } = self;
        let payload = lease_payload(&owner, fence, expires_at_ms, &limits)?;
        append_event(
            &tx,
            run.as_str(),
            sequence,
            EventMeta {
                kind: "ownership_acquired",
                actor: &owner,
                timestamp: now,
                causation: "ownership",
                command: None,
            },
            &payload,
            &limits,
        )?;
        tx.commit()?;
        Ok(RunLease {
            run_id: run,
            owner,
            fence,
        })
    }

    fn validate(
        &self,
        tx: &rusqlite::Transaction<'_>,
        header: &RunHeader,
    ) -> Result<i64, StoreError> {
        let Self {
            ref run,
            acquisition,
            now_ms,
            expires_at_ms,
            ..
        } = *self;
        if header.status.is_terminal() {
            return Err(StoreError::Terminal);
        }
        if acquisition == Acquisition::Parked {
            let parked: bool = tx.query_row(
                "SELECT owner IS NULL AND eligible_at_ms>0 FROM runs WHERE run_id=?1",
                [run.as_str()],
                |row| row.get(0),
            )?;
            if !parked {
                return Err(StoreError::Fenced);
            }
        }
        let now = now_ms.max(header.last_time_ms);
        if expires_at_ms <= now {
            return Err(StoreError::Invalid);
        }
        if header.owner.is_some() && header.expires_at_ms.is_some_and(|expiry| expiry > now) {
            return Err(StoreError::Fenced);
        }
        Ok(now)
    }

    fn assign(
        &self,
        tx: &rusqlite::Transaction<'_>,
        now: i64,
        fence: i64,
        sequence: i64,
    ) -> Result<(), StoreError> {
        let Self {
            ref run,
            ref owner,
            expires_at_ms,
            acquisition,
            ..
        } = *self;
        let updated = if acquisition == Acquisition::Due {
            tx.execute("UPDATE runs SET owner=?2,fence=?3,lease_expires_ms=?4,eligible_at_ms=?4,sequence=?5,last_time_ms=?6 WHERE run_id=?1 AND eligible_at_ms<=?6", params![run.as_str(), owner, fence, expires_at_ms, sequence, now])?
        } else {
            tx.execute("UPDATE runs SET owner=?2,fence=?3,lease_expires_ms=?4,eligible_at_ms=?4,sequence=?5,last_time_ms=?6 WHERE run_id=?1", params![run.as_str(), owner, fence, expires_at_ms, sequence, now])?
        };
        if updated != 1 {
            return Err(StoreError::Fenced);
        }
        Ok(())
    }
}
