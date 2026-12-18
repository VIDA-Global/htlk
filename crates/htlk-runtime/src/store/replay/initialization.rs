//! Validate the one-time start receipt and its initial root checkpoint.
use super::*;

impl ReplayState {
    pub(super) fn apply_initial(
        &mut self,
        entry: &JournalEntry,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        if !self.is_pristine() {
            return Err(StoreError::Corrupt);
        }
        let [body, host] = array::<2>(&entry.payload)?;
        let receipt = start_receipt(entry, host, self.header.fingerprint)?;
        self.apply_body(body, limits, true)?;
        self.check_root()?;
        self.account(
            0,
            receipt.principal.len()
                + receipt.fingerprint.to_string().len()
                + receipt.idempotency_key.len()
                + 96,
            limits,
        )?;
        self.start_receipt = Some(receipt);
        Ok(())
    }

    fn is_pristine(&self) -> bool {
        self.header.sequence == 1
            && self.header.owner.is_none()
            && self.header.fence == 0
            && self.records.is_empty()
            && self.start_receipt.is_none()
    }

    fn check_root(&self) -> Result<(), StoreError> {
        let root = RecordKey {
            family: RecordFamily::Scope,
            id: self.header.root_scope.to_string(),
        };
        let scope = self.records.get(&root).ok_or(StoreError::Corrupt)?;
        let Value::Map(fields) = &scope.0.payload else {
            return Err(StoreError::Corrupt);
        };
        let expected = if self.header.status == RunStatus::Failed {
            "failed"
        } else {
            "active"
        };
        if fields.get("status") != Some(&Value::Text(expected.into()))
            || fields.get("origin_executable")
                != Some(&Value::Text(self.header.fingerprint.to_string()))
        {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
}

fn start_receipt(
    entry: &JournalEntry,
    host: &Value,
    fingerprint: Digest,
) -> Result<ReplayedStartReceipt, StoreError> {
    let [principal, method, target, key, digest, expiry] = array::<6>(host)?;
    let principal = string(principal)?;
    let method = string(method)?;
    let key = string(key)?;
    let expires_at_ms = check_target(target, fingerprint, expiry, entry.timestamp_ms)?;
    check_actor(entry, principal, method, key)?;
    let request_digest = string(digest)?.parse().map_err(StoreError::corrupt)?;
    Ok(ReplayedStartReceipt {
        principal: principal.into(),
        fingerprint,
        idempotency_key: key.into(),
        request_digest,
        expires_at_ms,
    })
}

fn check_target(
    target: &Value,
    fingerprint: Digest,
    expiry: &Value,
    now: i64,
) -> Result<i64, StoreError> {
    let time = integer(expiry)?;
    if string(target)? != fingerprint.to_string() || time <= now {
        return Err(StoreError::Corrupt);
    }
    Ok(time)
}

fn check_actor(
    entry: &JournalEntry,
    principal: &str,
    method: &str,
    key: &str,
) -> Result<(), StoreError> {
    if method != "start_run"
        || key.is_empty()
        || principal != entry.actor
        || entry.causation != method
        || entry.command_id.as_deref() != Some(key)
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
