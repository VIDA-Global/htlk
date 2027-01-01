//! Atomic revisioned record transitions and recoverable journal/outbox delivery.
use super::*;
use crate::artifact::PreparedArtifact;
use htlk_executable::record_accounting::RecordAccounting;
use std::collections::BTreeSet;

mod batch;
mod delivery;
mod response;
pub(crate) use batch::PureBatch;
macro_rules! families {
    ($($name:ident => $wire:literal),+ $(,)?) => {
        /// Closed authoritative runtime record families; each payload is validated
        /// by its coordinator consumer before committing this storage transition.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub enum RecordFamily { $(#[doc = $wire] $name),+ }
        impl RecordFamily {
            /// Stable private database family spelling.
            pub const fn as_str(self) -> &'static str { match self { $(Self::$name => $wire),+ } }
            pub(crate) fn parse(value: &str) -> Result<Self, StoreError> {
                match value { $($wire => Ok(Self::$name)),+, _ => Err(StoreError::Corrupt) }
            }
        }
    };
}
families! {
    Scope => "scope", Invocation => "invocation", Guard => "guard", Binding => "binding",
    Manifest => "manifest", Attempt => "attempt", Response => "response", Wait => "wait",
    Reply => "reply", Approval => "approval", Reservation => "reservation", Usage => "usage",
    Artifact => "artifact", Cancellation => "cancellation", Extension => "extension",
    Loop => "loop", Timer => "timer", Observation => "observation", Tombstone => "tombstone",
}

/// Exact record key within a run. IDs are private names, not source-language paths.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RecordKey {
    /// Typed record family.
    pub family: RecordFamily,
    /// Exact opaque record name.
    pub id: String,
}

/// A trusted coordinator's compare-and-swap proposal. A finalized record cannot
/// subsequently be revised. This supplies storage integrity, not host authorization.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordWrite {
    /// Exact run-local key.
    pub key: RecordKey,
    /// None inserts; Some(n) requires an existing nonfinal revision n.
    pub expected_revision: Option<i64>,
    /// Make this record immutable after the transaction commits.
    pub final_record: bool,
    /// Bounded, consumer-validated canonical runtime record.
    pub payload: Value,
}

/// An authoritative bounded runtime record.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRecord {
    /// Exact run-local key.
    pub key: RecordKey,
    /// Initial insertion is revision one.
    pub revision: i64,
    /// Whether further mutation is prohibited.
    pub final_record: bool,
    /// Protected canonical runtime record data.
    pub payload: Value,
}

/// Trusted attribution and internal idempotent command identity.
#[derive(Clone, Debug)]
pub struct TransitionContext {
    /// Stable unique command key scoped by the target run.
    pub command_id: String,
    /// Authenticated principal or trusted runtime actor.
    pub actor: String,
    /// Stable cause/request identity retained across command retries.
    pub causation: String,
    /// Trusted observed time, clamped to committed coordinator time.
    pub timestamp_ms: i64,
}

/// An already validated additive installation's new active root pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootReplacement {
    /// Registered composed executable.
    pub fingerprint: Digest,
    /// Fresh extended-root scope instance.
    pub root_scope: ScopeInstanceId,
}

/// One atomic decision, complete record changes and optional run terminal/root
/// update. The service validates operation semantics before this trusted boundary.
#[derive(Clone, Debug)]
pub struct Transition {
    /// Attribution and idempotent command key.
    pub context: TransitionContext,
    /// Unique record keys; storage canonicalizes their order.
    pub writes: Vec<RecordWrite>,
    /// Optional immutable terminal run result.
    pub next_status: Option<RunStatus>,
    /// Optional new root, after runtime additive validation.
    pub root: Option<RootReplacement>,
    /// Compare active graph before a root installation or other guarded decision.
    pub expected_fingerprint: Option<Digest>,
}

/// Stable result of an internal command, including repeated identical commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitReceipt {
    /// The one authoritative journal sequence for this command.
    pub sequence: i64,
}

/// Closed version-0.1 journal transition schema selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalEvent {
    /// Terminal audit-window expiry records one immutable artifact tombstone.
    ArtifactExpired,
    /// Immutable host receipt appended after a terminal outcome, without work.
    TerminalReceipt,
    /// Initial root/inputs, contract result and authenticated host start receipt.
    RunInitialized,
    /// Initial fingerprint/root; sequence one, no owner.
    RunCreated,
    /// New owner, higher fence and expiry.
    OwnershipAcquired,
    /// Same owner/fence with renewed expiry.
    OwnershipRenewed,
    /// A verified quiescent run released the live owner until an external wake or timer.
    OwnershipParked,
    /// Complete revisioned records and optional terminal/root update.
    RecordsCommitted,
}

impl JournalEvent {
    fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "artifact_expired" => Ok(Self::ArtifactExpired),
            "terminal_receipt" => Ok(Self::TerminalReceipt),
            "run_initialized" => Ok(Self::RunInitialized),
            "run_created" => Ok(Self::RunCreated),
            "ownership_acquired" => Ok(Self::OwnershipAcquired),
            "ownership_renewed" => Ok(Self::OwnershipRenewed),
            "ownership_parked" => Ok(Self::OwnershipParked),
            "records_committed" => Ok(Self::RecordsCommitted),
            _ => Err(StoreError::Corrupt),
        }
    }
}

/// One complete committed journal entry. Payloads are protected runtime data.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalEntry {
    /// Target run.
    pub run_id: RunId,
    /// Strictly increasing per-run sequence.
    pub sequence: i64,
    /// Closed event schema.
    pub event: JournalEvent,
    /// Version, always exactly 0.1.
    pub record_version: &'static str,
    /// Authenticated or trusted actor attribution.
    pub actor: String,
    /// Authoritative persisted nondecreasing time.
    pub timestamp_ms: i64,
    /// Stable causal identity.
    pub causation: String,
    /// Internal idempotent command identity, if applicable.
    pub command_id: Option<String>,
    /// Complete typed-event canonical payload.
    pub payload: Value,
}

/// Recoverable hint for journal consumers. Redelivery cannot create a new result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxNotice {
    /// Target run.
    pub run_id: RunId,
    /// Committed journal event to inspect.
    pub sequence: i64,
}

pub(crate) struct GraphResponseCommit {
    pub namespace: String,
    pub attempt: crate::identity::AttemptId,
    pub response_digest: Digest,
    pub sequence: i64,
    pub first: Option<(i64, Transition)>,
}

impl SqliteStore {
    /// Atomically compare/revise records, update run status/root, append the complete
    /// decision and enqueue its outbox hint. An identical command returns its old
    /// receipt; a changed request under that key fails. Timestamp and worker lease
    /// are excluded from request identity so recovery can reconcile with new authority.
    /// An existing receipt identifies the original accepted transition; returning it
    /// does not establish a new synchronous replication acknowledgment for that write.
    ///
    /// # Errors
    /// Returns stale authority/revision, final record/run, idempotency conflict,
    /// active-fingerprint conflict, complete record limits or database failure.
    /// [`StoreError::CommitUnknown`] preserves the original operation's uncertainty;
    /// do not infer rollback or automatically repeat external work.
    pub async fn commit(
        &self,
        lease: &RunLease,
        transition: Transition,
    ) -> Result<CommitReceipt, StoreError> {
        self.commit_transition(lease, transition, None, Vec::new())
            .await
    }

    pub(crate) async fn commit_with_artifacts(
        &self,
        lease: &RunLease,
        transition: Transition,
        sequence: Option<i64>,
        blobs: Vec<PreparedArtifact>,
    ) -> Result<CommitReceipt, StoreError> {
        self.commit_execution(lease, transition, sequence, blobs, None)
            .await
    }

    pub(crate) async fn commit_execution(
        &self,
        lease: &RunLease,
        transition: Transition,
        sequence: Option<i64>,
        blobs: Vec<PreparedArtifact>,
        deadline: Option<std::time::Instant>,
    ) -> Result<CommitReceipt, StoreError> {
        let execution = ExecutionCommit { sequence, deadline };
        self.commit_transition(lease, transition, Some(execution), blobs)
            .await
    }

    async fn commit_transition(
        &self,
        lease: &RunLease,
        transition: Transition,
        execution: Option<ExecutionCommit>,
        mut blobs: Vec<PreparedArtifact>,
    ) -> Result<CommitReceipt, StoreError> {
        let limits = self.config.limits.clone();
        let mut prepared = PreparedTransition::new(lease, transition, &limits)?;
        artifacts::prepare_blobs(&mut blobs, &limits)?;
        prepared.blobs = blobs;
        let lease = lease.clone();
        self.connection
            .write_run(
                lease.run_id().to_string(),
                move |db| -> Result<CommitReceipt, StoreError> {
                    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let sequence = execution.as_ref().and_then(|commit| commit.sequence);
                    let receipt = prepared.apply_at_sequence(
                        &tx,
                        &lease,
                        &limits,
                        sequence,
                        execution.is_some(),
                    )?;
                    check_processing(execution.and_then(|commit| commit.deadline))?;
                    tx.commit()?;
                    Ok(receipt)
                },
            )
            .await
            .map_err(StoreError::from_worker)
    }

    /// Reads one authoritative record under the configured representation limits.
    ///
    /// # Errors
    /// Returns missing record, invalid/corrupt stored representation or SQLite failure.
    pub async fn record(&self, run: &RunId, key: &RecordKey) -> Result<StoredRecord, StoreError> {
        self.check_text(&key.id)?;
        let (run, key, limits) = (run.clone(), key.clone(), self.config.limits.clone());
        self.connection.point_read(move |db|->Result<StoredRecord,StoreError>{
            let (revision, final_record, payload) = db.query_row("SELECT revision,final,payload FROM records WHERE run_id=?1 AND family=?2 AND record_id=?3", params![run.as_str(),key.family.as_str(),key.id], |row| {
                let payload = row.get_ref(2)?.as_blob().map_err(StoreError::corrupt).and_then(|bytes| decode_stored(bytes, &limits));
                Ok((row.get::<_,i64>(0)?, row.get::<_,bool>(1)?, payload))
            })?;
            if revision<1 {return Err(StoreError::Corrupt)}
            Ok(StoredRecord{key,revision,final_record,payload: payload?})
        }).await.map_err(StoreError::from_worker)
    }

    pub(super) fn page_size(&self, page_size: usize) -> Result<i64, StoreError> {
        if page_size == 0 || page_size > self.config.max_page_size {
            return Err(StoreError::Invalid);
        }
        i64::try_from(page_size).map_err(StoreError::invalid)
    }
}

struct ExecutionCommit {
    sequence: Option<i64>,
    deadline: Option<std::time::Instant>,
}

pub(super) fn check_processing(deadline: Option<std::time::Instant>) -> Result<(), StoreError> {
    if deadline.is_some_and(|end| std::time::Instant::now() >= end) {
        return Err(StoreError::Deadline(FailureCode::Budget));
    }
    Ok(())
}

fn check_acceptance_deadline(write: &RecordWrite, now: i64) -> Result<(), StoreError> {
    if matches!(
        write.key.family,
        RecordFamily::Scope | RecordFamily::Invocation
    ) && let Value::Map(record) = &write.payload
        && record.get("status") == Some(&Value::Text("succeeded".into()))
        && matches!(record.get("deadline_ms"), Some(Value::Integer(expiry)) if now >= *expiry)
    {
        return Err(StoreError::Deadline(FailureCode::Timeout));
    }
    if write.key.family != RecordFamily::Wait {
        return Ok(());
    }
    let Value::Map(wait) = &write.payload else {
        return Err(StoreError::Invalid);
    };
    if wait.get("state") != Some(&Value::Text("accepted".into())) {
        return Ok(());
    }
    let Some(Value::Integer(expiry)) = wait.get("expires_at") else {
        return Err(StoreError::Invalid);
    };
    if now >= *expiry {
        let code = if wait.get("purpose") == Some(&Value::Text("approval".into())) {
            FailureCode::ApprovalDenied
        } else {
            FailureCode::WaitExpired
        };
        return Err(StoreError::Deadline(code));
    }
    Ok(())
}

enum JournalStep {
    Single(i64),
    Batch(i64),
}

pub(super) struct PreparedTransition {
    transition: Transition,
    request_digest: Digest,
    event_payload: Vec<u8>,
    writes: Vec<Vec<u8>>,
    blobs: Vec<PreparedArtifact>,
}

impl PreparedTransition {
    pub fn new(
        lease: &RunLease,
        mut transition: Transition,
        limits: &Limits,
    ) -> Result<Self, StoreError> {
        timestamp(transition.context.timestamp_ms)?;
        for text in [
            &transition.context.command_id,
            &transition.context.actor,
            &transition.context.causation,
        ] {
            RecordAccounting::new(limits)?
                .text(text, 0)
                .map_err(StoreError::invalid)?;
        }
        let body = transition_body(&mut transition, limits)?;
        let request_digest = command_digest(
            lease.run_id(),
            &transition.context.actor,
            &transition.context.causation,
            &body,
            limits,
        )?;
        let event_payload = cbor::encode(
            &Value::Array(vec![
                Value::Text(lease.owner.clone()),
                Value::Integer(lease.fence),
                body,
            ]),
            limits,
        )?;
        let writes = transition
            .writes
            .iter()
            .map(|write| Ok(cbor::encode(&write.payload, limits)?))
            .collect::<Result<Vec<_>, StoreError>>()?;
        Ok(Self {
            transition,
            request_digest,
            event_payload,
            writes,
            blobs: Vec::new(),
        })
    }

    // The same transactional trust boundary is used by ordinary graph commits and
    // callback accounting. The caller owns the transaction and commits all facts together.
    pub fn apply(
        self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
    ) -> Result<CommitReceipt, StoreError> {
        self.apply_at_sequence(tx, lease, limits, None, false)
    }

    fn command_id(&self) -> &str {
        &self.transition.context.command_id
    }

    fn event(&self, timestamp: i64) -> EventMeta<'_> {
        EventMeta {
            kind: "records_committed",
            actor: &self.transition.context.actor,
            timestamp,
            causation: &self.transition.context.causation,
            command: Some(self.command_id()),
        }
    }

    fn authorize(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        sequence: Option<i64>,
        coordinated: bool,
    ) -> Result<(RunHeader, i64), StoreError> {
        let header = load_header(tx, &lease.run_id)?;
        let mut now = self
            .transition
            .context
            .timestamp_ms
            .max(header.last_time_ms);
        if coordinated {
            now = runs::observed_time(tx, now)?;
        }
        check_authority(&header, lease, now)?;
        if sequence.is_some_and(|expected| header.sequence != expected) {
            return Err(StoreError::Conflict);
        }
        Ok((header, now))
    }

    fn apply_at_sequence(
        self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
        sequence: Option<i64>,
        coordinated: bool,
    ) -> Result<CommitReceipt, StoreError> {
        let (header, now) = self.authorize(tx, lease, sequence, coordinated)?;
        if let Some(sequence) = self.receipt(tx, lease, limits)? {
            return Ok(CommitReceipt { sequence });
        }
        self.check_header(&header)?;
        artifacts::stage_blobs(tx, &self.blobs)?;
        self.accept_records(tx, lease, JournalStep::Single(header.sequence), now, limits)?;
        self.publish(tx, lease, limits, header, now)
    }

    fn publish(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
        header: RunHeader,
        now: i64,
    ) -> Result<CommitReceipt, StoreError> {
        let sequence = header.sequence.checked_add(1).ok_or(StoreError::Invalid)?;
        let transition = &self.transition;
        let fingerprint = transition
            .root
            .as_ref()
            .map_or(header.fingerprint, |root| root.fingerprint);
        let root = transition
            .root
            .as_ref()
            .map_or(header.root_scope, |root| root.root_scope);
        tx.execute("UPDATE runs SET fingerprint=?2,root_scope=?3,status=?4,sequence=?5,last_time_ms=?6 WHERE run_id=?1",
            params![lease.run_id.as_str(), fingerprint.to_string(), root.to_string(), transition.next_status.unwrap_or(header.status).as_str(), sequence, now])?;
        if tx.journal_ranges() {
            tx.execute(
                "INSERT INTO outbox(run_id,sequence) VALUES(?1,?2)",
                params![lease.run_id.as_str(), sequence],
            )?;
        } else {
            append_event(
                tx,
                lease.run_id.as_str(),
                sequence,
                self.event(now),
                &self.event_payload,
                limits,
            )?;
        }
        tx.execute(
            "INSERT INTO commands(run_id,command_id,request_digest,sequence) VALUES(?1,?2,?3,?4)",
            params![
                lease.run_id.as_str(),
                self.command_id(),
                self.request_digest.to_string(),
                sequence
            ],
        )?;
        Ok(CommitReceipt { sequence })
    }

    fn receipt(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
    ) -> Result<Option<i64>, StoreError> {
        let old = tx
            .query_row(
                "SELECT request_digest,sequence FROM commands WHERE run_id=?1 AND command_id=?2",
                params![lease.run_id.as_str(), self.command_id()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        if let Some((digest, sequence)) = old {
            if digest != self.request_digest.to_string() {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(Some(sequence));
        }
        self.pure_receipt(tx, lease, limits)
    }

    fn pure_receipt(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        limits: &Limits,
    ) -> Result<Option<i64>, StoreError> {
        let journaled = tx.query_row(
            "SELECT actor,causation,payload,sequence FROM journal WHERE pure_receipt=1 AND run_id=?1 AND command_id=?2",
            params![lease.run_id.as_str(), self.command_id()],
            |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,Vec<u8>>(2)?,row.get::<_,i64>(3)?)),
        ).optional()?;
        let Some((actor, causation, encoded, sequence)) = journaled else {
            return Ok(None);
        };
        let payload = decode_stored(&encoded, limits)?;
        if replay::recorded_command_digest(lease.run_id(), &actor, &causation, &payload, limits)?
            != self.request_digest
        {
            return Err(StoreError::IdempotencyConflict);
        }
        Ok(Some(sequence))
    }

    fn check_header(&self, header: &RunHeader) -> Result<(), StoreError> {
        let transition = &self.transition;
        if header.status.is_terminal() {
            return Err(StoreError::Terminal);
        }
        if transition
            .expected_fingerprint
            .is_some_and(|fp| fp != header.fingerprint)
        {
            return Err(StoreError::Conflict);
        }
        if transition
            .next_status
            .is_some_and(|status| !header.status.can_transition_to(status))
        {
            return Err(StoreError::Terminal);
        }
        Ok(())
    }

    // Range-backed checkpoints can be read by a later validator in this same
    // transaction. Stage their event after admission and receipt checks. Any
    // error rolls back the event, projection queue, heads and outbox together.
    fn accept_records(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        step: JournalStep,
        now: i64,
        limits: &Limits,
    ) -> Result<i64, StoreError> {
        let (previous, pure) = match step {
            JournalStep::Single(n) => (n, false),
            JournalStep::Batch(n) => (n, true),
        };
        let sequence = previous.checked_add(1).ok_or(StoreError::Invalid)?;
        let stage = || {
            append_journal(
                tx,
                (lease.run_id.as_str(), sequence),
                self.event(now),
                &self.event_payload,
                limits,
                pure,
            )
        };
        let source = if tx.journal_ranges() {
            stage()?;
            Some(ranges::Cursor::new(
                &self.event_payload,
                lease,
                self.writes.len(),
                tx.last_insert_rowid(),
                sequence,
            ))
        } else {
            None
        };
        self.apply_records(tx, lease, now, limits, source)?;
        if pure && !tx.journal_ranges() {
            stage()?;
        }
        Ok(sequence)
    }

    fn apply_records(
        &self,
        tx: &rusqlite::Transaction<'_>,
        lease: &RunLease,
        now: i64,
        limits: &Limits,
        mut source: Option<ranges::Cursor<'_>>,
    ) -> Result<(), StoreError> {
        let transition = &self.transition;
        transition
            .writes
            .iter()
            .try_for_each(|write| check_acceptance_deadline(write, now))?;
        for (write, payload) in transition.writes.iter().zip(&self.writes) {
            artifacts::check_artifact_write(tx, &lease.run_id, write, limits)?;
            let revision = checked_revision(tx, lease, write)?;
            if let Some(cursor) = &mut source {
                cursor.save(tx, &lease.run_id, write, revision, payload)?;
            } else {
                write_checkpoint(tx, &lease.run_id, write, revision, payload)?;
            }
        }
        retention::check_references(tx, &transition.writes, limits)?;
        artifacts::check_output_publication(tx, &lease.run_id, &transition.writes, limits)?;
        Ok(())
    }
}

fn checked_revision(
    tx: &rusqlite::Transaction<'_>,
    lease: &RunLease,
    write: &RecordWrite,
) -> Result<i64, StoreError> {
    let old = tx
        .query_row(
            "SELECT revision,final FROM records WHERE run_id=?1 AND family=?2 AND record_id=?3",
            params![
                lease.run_id.as_str(),
                write.key.family.as_str(),
                write.key.id
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?;
    if old.is_some_and(|(_, final_record)| final_record) {
        return Err(StoreError::Terminal);
    }
    if old.map(|(revision, _)| revision) != write.expected_revision {
        return Err(StoreError::Conflict);
    }
    next_revision(write.expected_revision)
}

pub(super) fn checkpoint_payload(
    db: &rusqlite::Connection,
    payload: &[u8],
) -> Result<String, StoreError> {
    let digest = htlk_executable::digest::hash_bytes(payload).to_string();
    if db.execute(
        "INSERT OR IGNORE INTO checkpoint_payloads(payload_digest,payload) VALUES(?1,?2)",
        params![digest, payload],
    )? == 0
    {
        let exact = db.query_row(
            "SELECT payload=?2 FROM checkpoint_payloads WHERE payload_digest=?1",
            params![digest, payload],
            |row| row.get::<_, bool>(0),
        )?;
        if !exact {
            return Err(StoreError::Corrupt);
        }
    }
    Ok(digest)
}

pub(super) fn write_checkpoint(
    tx: &rusqlite::Transaction<'_>,
    run: &RunId,
    write: &RecordWrite,
    revision: i64,
    payload: &[u8],
) -> Result<(), StoreError> {
    let digest = checkpoint_payload(tx, payload)?;
    let sql = if tx.journal_ranges() {
        "INSERT INTO record_heads(run_id,family,record_id,revision,final,payload_digest) VALUES(?1,?2,?3,?4,?5,?6)
        ON CONFLICT(run_id,family,record_id) DO UPDATE SET revision=excluded.revision,final=excluded.final,payload_digest=excluded.payload_digest,event_id=NULL,event_sequence=NULL,payload_start=NULL,payload_size=NULL"
    } else {
        "INSERT INTO record_heads(run_id,family,record_id,revision,final,payload_digest) VALUES(?1,?2,?3,?4,?5,?6)
        ON CONFLICT(run_id,family,record_id) DO UPDATE SET revision=excluded.revision,final=excluded.final,payload_digest=excluded.payload_digest"
    };
    tx.execute(
        sql,
        params![
            run.as_str(),
            write.key.family.as_str(),
            write.key.id,
            revision,
            write.final_record,
            digest
        ],
    )?;
    Ok(())
}

pub(super) fn next_revision(previous: Option<i64>) -> Result<i64, StoreError> {
    match previous {
        None => Ok(1),
        Some(n) if n >= 1 => n.checked_add(1).ok_or(StoreError::Invalid),
        _ => Err(StoreError::Invalid),
    }
}

pub(super) fn transition_body(
    transition: &mut Transition,
    limits: &Limits,
) -> Result<Value, StoreError> {
    transition.writes.sort_by(|a, b| a.key.cmp(&b.key));
    let mut unique = BTreeSet::new();
    let mut accounting = RecordAccounting::new(limits)?;
    accounting.collection(4, 0).map_err(StoreError::invalid)?;
    accounting
        .collection(transition.writes.len(), 1)
        .map_err(StoreError::invalid)?;
    let mut writes = Vec::new();
    for write in &transition.writes {
        next_revision(write.expected_revision)?;
        if !unique.insert(&write.key) {
            return Err(StoreError::Conflict);
        }
        account_write(&mut accounting, write)?;
        writes.push(Value::Array(vec![
            Value::Text(write.key.family.as_str().into()),
            Value::Text(write.key.id.clone()),
            write.expected_revision.map_or(Value::Null, Value::Integer),
            Value::Bool(write.final_record),
            write.payload.clone(),
        ]));
    }
    let status = transition
        .next_status
        .map_or(Value::Null, |s| Value::Text(s.as_str().into()));
    let root = transition.root.as_ref().map_or(Value::Null, |r| {
        Value::Array(vec![
            Value::Text(r.fingerprint.to_string()),
            Value::Text(r.root_scope.to_string()),
        ])
    });
    let expected = transition
        .expected_fingerprint
        .map_or(Value::Null, |fp| Value::Text(fp.to_string()));
    let body = Value::Array(vec![Value::Array(writes), status, root, expected]);
    RecordAccounting::new(limits)?
        .value(&body, 0)
        .map_err(StoreError::invalid)?;
    Ok(body)
}

pub(super) fn command_digest(
    run: &RunId,
    actor: &str,
    causation: &str,
    body: &Value,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    crate::identity::hash(
        "store_command",
        &[
            &Value::Text(actor.into()),
            &Value::Text(causation.into()),
            &Value::Text(run.as_str().into()),
            body,
        ],
        limits,
    )
    .map_err(StoreError::invalid)
}

pub(super) fn decode_stored(bytes: &[u8], limits: &Limits) -> Result<Value, StoreError> {
    cbor::decode(bytes, limits).map_err(|e| {
        if matches!(e.kind(), cbor::ErrorKind::LimitExceeded { .. }) {
            StoreError::Invalid
        } else {
            StoreError::Corrupt
        }
    })
}

pub(super) fn text(
    row: &rusqlite::Row<'_>,
    index: usize,
    limits: &Limits,
) -> Result<String, StoreError> {
    let text = row.get_ref(index)?.as_str().map_err(StoreError::corrupt)?;
    if text.len() > limits.max_document_bytes {
        return Err(StoreError::Invalid);
    }
    Ok(text.into())
}

fn account_write(
    accounting: &mut RecordAccounting<'_>,
    write: &RecordWrite,
) -> Result<(), StoreError> {
    accounting.collection(5, 2).map_err(StoreError::invalid)?;
    accounting
        .text(write.key.family.as_str(), 3)
        .map_err(StoreError::invalid)?;
    accounting
        .text(&write.key.id, 3)
        .map_err(StoreError::invalid)?;
    accounting
        .value(
            &write.expected_revision.map_or(Value::Null, Value::Integer),
            3,
        )
        .map_err(StoreError::invalid)?;
    accounting
        .value(&Value::Bool(write.final_record), 3)
        .map_err(StoreError::invalid)?;
    accounting
        .value(&write.payload, 3)
        .map_err(StoreError::invalid)?;
    Ok(())
}
