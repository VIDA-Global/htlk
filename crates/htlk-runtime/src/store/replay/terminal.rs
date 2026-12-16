//! Verify original terminal replies and label-preserving artifact tombstones.
use super::*;
impl ReplayState {
    pub(super) fn apply_terminal(
        &mut self,
        entry: &JournalEntry,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        if !self.header.status.is_terminal() {
            return Err(StoreError::Corrupt);
        }
        let [writes, status, root, expected] = array::<4>(&entry.payload)?;
        if !matches!(
            (status, root, expected),
            (Value::Null, Value::Null, Value::Null)
        ) {
            return Err(StoreError::Corrupt);
        }
        let [write] = array::<1>(writes)?;
        let (id, fields) = final_write(entry, write)?;
        check_attribution(entry, id, fields)?;
        if entry.event == JournalEvent::ArtifactExpired {
            self.verify_artifact(string(id)?, fields, limits)?;
        }
        self.apply_body(&entry.payload, limits, false)
    }
    fn verify_artifact(
        &self,
        id: &str,
        fields: &cbor::Map,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let source = self
            .records
            .get(&RecordKey {
                family: RecordFamily::Artifact,
                id: id.into(),
            })
            .ok_or(StoreError::Corrupt)?;
        let metadata = crate::artifact::ArtifactMetadata::from_value(&source.0.payload, limits)
            .map_err(|_| StoreError::Corrupt)?;
        if !source.0.final_record
            || metadata.artifact_id().to_string() != id
            || fields.get("influence_labels")
                != Some(
                    &metadata
                        .security_labels()
                        .to_value(limits)
                        .map_err(|_| StoreError::Corrupt)?,
                )
        {
            return Err(StoreError::Corrupt);
        }
        Ok(())
    }
}
fn final_write<'a>(
    entry: &JournalEntry,
    write: &'a Value,
) -> Result<(&'a Value, &'a cbor::Map), StoreError> {
    let [family, id, revision, final_record, payload] = array::<5>(write)?;
    let expected_family = if entry.event == JournalEvent::TerminalReceipt {
        "reply"
    } else {
        "tombstone"
    };
    if string(family)? != expected_family
        || !matches!((revision, final_record), (Value::Null, Value::Bool(true)))
        || entry.command_id.as_deref() != Some(string(id)?)
    {
        return Err(StoreError::Corrupt);
    }
    let Value::Map(fields) = payload else {
        return Err(StoreError::Corrupt);
    };
    Ok((id, fields))
}
fn check_attribution(
    entry: &JournalEntry,
    id: &Value,
    fields: &cbor::Map,
) -> Result<(), StoreError> {
    if entry.event == JournalEvent::TerminalReceipt
        && (fields.get("principal") != Some(&Value::Text(entry.actor.clone()))
            || fields.get("method") != Some(&Value::Text(entry.causation.clone())))
    {
        return Err(StoreError::Corrupt);
    }
    if entry.event == JournalEvent::ArtifactExpired
        && (fields.get("artifact_id") != Some(id)
            || fields.get("expired_at_ms") != Some(&Value::Integer(entry.timestamp_ms))
            || fields.get("reason") != Some(&Value::Text("retention_expired".into()))
            || entry.causation != "expire_artifact")
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
