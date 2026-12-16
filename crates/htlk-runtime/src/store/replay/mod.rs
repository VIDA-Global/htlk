//! Capability-free reconstruction of private journal transitions.
use super::transitions::{command_digest, next_revision};
use super::*;
use std::collections::BTreeMap;
mod initialization;
mod ownership;
mod records;
mod terminal;

pub(super) fn recorded_command_digest(
    run: &RunId,
    actor: &str,
    causation: &str,
    payload: &Value,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    let [_, _, body] = array::<3>(payload)?;
    command_digest(run, actor, causation, body, limits)
}

/// Bounded journal reconstruction, with no database connection or dispatch
/// capability. This is a verification/recovery aid, not compiler admission proof.
/// Apply successive bounded pages rather than retaining the complete history.
pub struct ReplayState {
    header: RunHeader,
    records: BTreeMap<RecordKey, (StoredRecord, usize)>,
    commands: BTreeMap<String, (Digest, i64)>,
    start_receipt: Option<ReplayedStartReceipt>,
    retained_bytes: usize,
}
/// Reconstructed authenticated host start identity and retention facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayedStartReceipt {
    /// Authenticated original principal.
    pub principal: String,
    /// Registered target graph.
    pub fingerprint: Digest,
    /// Original required idempotency key.
    pub idempotency_key: String,
    /// Complete semantic host request digest.
    pub request_digest: Digest,
    /// Advertised receipt expiry in authoritative coordinator time.
    pub expires_at_ms: i64,
}
impl ReplayState {
    /// Starts reconstruction from sequence one's creation event.
    ///
    /// # Errors
    /// Returns wrong version/schema/sequence or bounded-representation failures.
    pub fn begin(entry: &JournalEntry, limits: &Limits) -> Result<Self, StoreError> {
        creation(entry)?;
        let [fingerprint, root] = array::<2>(&entry.payload)?;
        let fingerprint = string(fingerprint)?
            .parse()
            .map_err(|_| StoreError::Corrupt)?;
        let root_scope = string(root)?.parse().map_err(|_| StoreError::Corrupt)?;
        cbor::encode(&entry.payload, limits)?;
        Ok(Self {
            header: RunHeader {
                run_id: entry.run_id.clone(),
                fingerprint,
                root_scope,
                status: RunStatus::Running,
                sequence: 1,
                owner: None,
                fence: 0,
                expires_at_ms: None,
                last_time_ms: entry.timestamp_ms,
            },
            records: BTreeMap::new(),
            commands: BTreeMap::new(),
            start_receipt: None,
            retained_bytes: 0,
        })
    }
    /// Reconstructs one subsequent committed decision. No MCP operation is invoked.
    /// Malformed events must be treated as failed recovery; discard the replay
    /// state after an error rather than continuing from a partially checked event.
    ///
    /// # Errors
    /// Returns gaps, altered ownership/revisions/final outcomes, wrong event schemas,
    /// changed command identities or bounded state/payload limits.
    pub fn apply(&mut self, entry: &JournalEntry, limits: &Limits) -> Result<(), StoreError> {
        self.check_successor(entry, limits)?;
        match entry.event {
            JournalEvent::TerminalReceipt | JournalEvent::ArtifactExpired => {
                self.apply_terminal(entry, limits)
            }
            JournalEvent::RunCreated => Err(StoreError::Corrupt),
            JournalEvent::RunInitialized => self.apply_initial(entry, limits),
            JournalEvent::OwnershipParked => self.park(entry),
            JournalEvent::OwnershipAcquired | JournalEvent::OwnershipRenewed => self.claim(entry),
            JournalEvent::RecordsCommitted => self.apply_records(entry, limits),
        }?;
        self.header.sequence = entry.sequence;
        self.header.last_time_ms = entry.timestamp_ms;
        Ok(())
    }
    fn check_successor(&self, entry: &JournalEntry, limits: &Limits) -> Result<(), StoreError> {
        if entry.run_id != self.header.run_id
            || entry.sequence
                != self
                    .header
                    .sequence
                    .checked_add(1)
                    .ok_or(StoreError::Corrupt)?
            || entry.record_version != "0.1"
            || entry.timestamp_ms < self.header.last_time_ms
        {
            return Err(StoreError::Corrupt);
        }
        cbor::encode(&entry.payload, limits)?;
        Ok(())
    }
    fn account(&mut self, removed: usize, added: usize, limits: &Limits) -> Result<(), StoreError> {
        self.retained_bytes = self
            .retained_bytes
            .checked_sub(removed)
            .and_then(|n| n.checked_add(added))
            .ok_or(StoreError::Invalid)?;
        if self.retained_bytes > limits.max_document_bytes {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }
    /// Reconstructed authority header, for comparison with committed rows.
    pub fn header(&self) -> &RunHeader {
        &self.header
    }
    /// Authenticated host start receipt reconstructed from initialization, if any.
    pub fn start_receipt(&self) -> Option<&ReplayedStartReceipt> {
        self.start_receipt.as_ref()
    }
    /// Reconstructed authoritative record; derived indexes are not necessary.
    pub fn record(&self, key: &RecordKey) -> Option<&StoredRecord> {
        self.records.get(key).map(|(record, _)| record)
    }
    /// Reconstructed internal command receipt and its semantic request digest.
    pub fn command(&self, key: &str) -> Option<(Digest, CommitReceipt)> {
        self.commands.get(key).map(|(digest, sequence)| {
            (
                *digest,
                CommitReceipt {
                    sequence: *sequence,
                },
            )
        })
    }
}
fn array<const N: usize>(value: &Value) -> Result<&[Value; N], StoreError> {
    let Value::Array(values) = value else {
        return Err(StoreError::Corrupt);
    };
    values
        .as_slice()
        .try_into()
        .map_err(|_| StoreError::Corrupt)
}
fn string(value: &Value) -> Result<&str, StoreError> {
    if let Value::Text(text) = value {
        Ok(text)
    } else {
        Err(StoreError::Corrupt)
    }
}
fn integer(value: &Value) -> Result<i64, StoreError> {
    if let Value::Integer(n) = value {
        Ok(*n)
    } else {
        Err(StoreError::Corrupt)
    }
}
fn creation(entry: &JournalEntry) -> Result<(), StoreError> {
    if entry.sequence != 1
        || entry.event != JournalEvent::RunCreated
        || entry.record_version != "0.1"
        || entry.command_id.is_some()
    {
        return Err(StoreError::Corrupt);
    }
    timestamp(entry.timestamp_ms).map_err(|_| StoreError::Corrupt)?;
    Ok(())
}
