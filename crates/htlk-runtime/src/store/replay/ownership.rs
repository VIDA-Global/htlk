//! Reconstruct fences and lease intervals independently of live store authority.
use super::*;
impl ReplayState {
    pub(super) fn park(&mut self, entry: &JournalEntry) -> Result<(), StoreError> {
        let [owner, fence, wake] = array::<3>(&entry.payload)?;
        let lease = lease(entry, owner, fence)?;
        if self.header.status.is_terminal()
            || lease.owner != entry.actor
            || entry.command_id.is_some()
            || entry.causation != "ownership"
            || integer(wake)? < entry.timestamp_ms
        {
            return Err(StoreError::Corrupt);
        }
        check_authority(&self.header, &lease, entry.timestamp_ms)
            .map_err(|_| StoreError::Corrupt)?;
        self.header.owner = None;
        self.header.expires_at_ms = None;
        Ok(())
    }
    pub(super) fn claim(&mut self, entry: &JournalEntry) -> Result<(), StoreError> {
        if self.header.status.is_terminal() || entry.command_id.is_some() {
            return Err(StoreError::Corrupt);
        }
        let [owner, fence, expiry] = array::<3>(&entry.payload)?;
        let lease = lease(entry, owner, fence)?;
        let expiry = integer(expiry)?;
        if lease.owner != entry.actor || expiry <= entry.timestamp_ms {
            return Err(StoreError::Corrupt);
        }
        self.validate_claim(entry, &lease, expiry)?;
        self.header.owner = Some(lease.owner);
        self.header.fence = lease.fence;
        self.header.expires_at_ms = Some(expiry);
        Ok(())
    }
    fn validate_claim(
        &self,
        entry: &JournalEntry,
        lease: &RunLease,
        expiry: i64,
    ) -> Result<(), StoreError> {
        match entry.event {
            JournalEvent::OwnershipAcquired => self.acquire(lease.fence, entry.timestamp_ms),
            JournalEvent::OwnershipRenewed => {
                check_authority(&self.header, lease, entry.timestamp_ms)
                    .map_err(|_| StoreError::Corrupt)?;
                if self.header.expires_at_ms.is_some_and(|old| expiry < old) {
                    return Err(StoreError::Corrupt);
                }
                Ok(())
            }
            _ => Err(StoreError::Corrupt),
        }
    }
    fn acquire(&self, fence: i64, now: i64) -> Result<(), StoreError> {
        if fence
            != self
                .header
                .fence
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?
            || (self.header.owner.is_some() && self.header.expires_at_ms.is_some_and(|t| t > now))
        {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
}
pub(super) fn lease(
    entry: &JournalEntry,
    owner: &Value,
    fence: &Value,
) -> Result<RunLease, StoreError> {
    Ok(RunLease {
        run_id: entry.run_id.clone(),
        owner: string(owner)?.into(),
        fence: integer(fence)?,
    })
}
