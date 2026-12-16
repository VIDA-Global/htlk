//! Validate write ordering, immutable final outcomes and bounded revision replacement.
use super::*;
impl ReplayState {
    pub(super) fn apply_records(
        &mut self,
        entry: &JournalEntry,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let [owner, fence, body] = array::<3>(&entry.payload)?;
        let lease = ownership::lease(entry, owner, fence)?;
        check_authority(&self.header, &lease, entry.timestamp_ms)
            .map_err(|_| StoreError::Corrupt)?;
        if self.header.status.is_terminal() {
            return Err(StoreError::Corrupt);
        }
        let command = entry.command_id.as_ref().ok_or(StoreError::Corrupt)?;
        if self.commands.contains_key(command) {
            return Err(StoreError::Corrupt);
        }
        let digest = recorded_command_digest(
            &entry.run_id,
            &entry.actor,
            &entry.causation,
            &entry.payload,
            limits,
        )?;
        self.apply_body(body, limits, false)?;
        self.account(0, command.len() + 96, limits)?;
        self.commands
            .insert(command.clone(), (digest, entry.sequence));
        Ok(())
    }
    pub(super) fn apply_body(
        &mut self,
        body: &Value,
        limits: &Limits,
        initial: bool,
    ) -> Result<(), StoreError> {
        let [writes, status, root, expected] = array::<4>(body)?;
        self.check_transition(root, status, expected, initial)?;
        self.apply_writes(writes, initial, limits)?;
        self.apply_status(status, initial)?;
        self.replace_root(root)
    }
    fn replace_root(&mut self, root: &Value) -> Result<(), StoreError> {
        if !matches!(root, Value::Null) {
            let [fingerprint, root] = array::<2>(root)?;
            self.header.fingerprint = string(fingerprint)?
                .parse()
                .map_err(|_| StoreError::Corrupt)?;
            self.header.root_scope = string(root)?.parse().map_err(|_| StoreError::Corrupt)?;
        }
        Ok(())
    }
    fn check_transition(
        &self,
        root: &Value,
        status: &Value,
        expected: &Value,
        initial: bool,
    ) -> Result<(), StoreError> {
        if initial
            && (!matches!(root, Value::Null)
                || !matches!(status, Value::Null | Value::Text(_))
                || matches!(expected, Value::Null))
        {
            return Err(StoreError::Corrupt);
        }
        if !matches!(expected, Value::Null)
            && string(expected)? != self.header.fingerprint.to_string()
        {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
    fn apply_status(&mut self, status: &Value, initial: bool) -> Result<(), StoreError> {
        if !matches!(status, Value::Null) {
            let next = match string(status)? {
                "succeeded" => RunStatus::Succeeded,
                "failed" => RunStatus::Failed,
                "cancelled" => RunStatus::Cancelled,
                _ => return Err(StoreError::Corrupt),
            };
            if initial && next != RunStatus::Failed {
                return Err(StoreError::Corrupt);
            }
            if !self.header.status.can_transition_to(next) {
                return Err(StoreError::Corrupt);
            }
            self.header.status = next;
        }
        Ok(())
    }
    fn apply_writes(
        &mut self,
        writes: &Value,
        initial: bool,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Value::Array(writes) = writes else {
            return Err(StoreError::Corrupt);
        };
        let mut previous = None;
        for write in writes {
            let [family, id, expected, final_record, payload] = array::<5>(write)?;
            let key = record_key(family, id, initial)?;
            if previous.as_ref().is_some_and(|old| old >= &key) {
                return Err(StoreError::Corrupt);
            }
            previous = Some(key.clone());
            let expected = expected_revision(expected, initial)?;
            let Value::Bool(final_record) = final_record else {
                return Err(StoreError::Corrupt);
            };
            let (revision, old_size) = self.revision(&key, expected)?;
            let bytes = cbor::encode(write, limits)?.len();
            self.account(old_size, bytes, limits)?;
            self.records.insert(
                key.clone(),
                (
                    StoredRecord {
                        key,
                        revision,
                        final_record: *final_record,
                        payload: payload.clone(),
                    },
                    bytes,
                ),
            );
        }
        Ok(())
    }
    fn revision(&self, key: &RecordKey, expected: Option<i64>) -> Result<(i64, usize), StoreError> {
        let old = self.records.get(key);
        if old.is_some_and(|(r, _)| r.final_record) || old.map(|(r, _)| r.revision) != expected {
            return Err(StoreError::Corrupt);
        }
        let revision = next_revision(expected).map_err(|_| StoreError::Corrupt)?;
        Ok((revision, old.map_or(0, |(_, size)| *size)))
    }
}
fn expected_revision(expected: &Value, initial: bool) -> Result<Option<i64>, StoreError> {
    let expected = if matches!(expected, Value::Null) {
        None
    } else {
        Some(integer(expected)?)
    };
    if initial && expected.is_some() {
        return Err(StoreError::Corrupt);
    }
    Ok(expected)
}
fn record_key(family: &Value, id: &Value, initial: bool) -> Result<RecordKey, StoreError> {
    let key = RecordKey {
        family: RecordFamily::parse(string(family)?)?,
        id: string(id)?.into(),
    };
    if initial
        && !matches!(
            key.family,
            RecordFamily::Scope
                | RecordFamily::Artifact
                | RecordFamily::Usage
                | RecordFamily::Timer
        )
    {
        return Err(StoreError::Corrupt);
    }
    Ok(key)
}
