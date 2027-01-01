//! Bounded scheduling metadata retained only by the active coordinator.
use crate::store::{RecordFamily, RecordKey, RecordWrite, StoredRecord};
use htlk_executable::cbor::{self, Limits};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

pub(super) type Slot = Option<WorkingSet>;
tokio::task_local! { pub(super) static WORKING: RefCell<Slot>; }
// Across an external call the pre-dispatch projection is not a valid read
// snapshot. Only receipt installation can access it. A callback, renewal or
// any other writer that intervenes breaks adjacency and forces a rebuild.
tokio::task_local! { static DETACHED: RefCell<Slot>; }

pub(super) async fn detached<F: Future>(slot: Slot, work: F) -> (F::Output, Slot) {
    let mut flight = std::pin::pin!(DETACHED.scope(slot.into(), WORKING.scope(None.into(), work)));
    let result = flight.as_mut().await;
    let slot = flight.as_mut().take_value().and_then(RefCell::into_inner);
    (result, slot)
}

pub(super) async fn in_flight<F: Future>(work: F) -> F::Output {
    let slot = WORKING.try_with(|s| s.borrow_mut().take()).ok().flatten();
    let (result, slot) = detached(slot, work).await;
    let _ = WORKING.try_with(|s| *s.borrow_mut() = slot);
    result
}

pub(super) fn install<R>(f: impl FnOnce(&mut WorkingSet) -> R) -> Option<R> {
    if DETACHED.try_with(|_| ()).is_ok() {
        DETACHED.with(|s| s.borrow_mut().as_mut().map(f))
    } else {
        with(f)
    }
}

/// Per-run scheduling cache budgets. Zero disables the corresponding cache.
#[derive(Clone, Copy, Debug)]
pub struct WorkingLimits {
    /// Deferred dependencies.
    pub waiting: usize,
    /// Retained records.
    pub records: usize,
    /// Charged bytes, also bounded by the document limit.
    pub bytes: usize,
}

impl Default for WorkingLimits {
    fn default() -> Self {
        Self {
            waiting: 65_536,
            records: 65_536,
            bytes: 32 * 1024 * 1024,
        }
    }
}

#[derive(Default)]
pub(super) struct WorkingSet {
    budget: WorkingLimits,
    pub sequence: i64,
    pub scopes_complete: bool,
    pub deadline_hint: Option<i64>,
    records: BTreeMap<RecordKey, (StoredRecord, usize)>,
    missing_guards: BTreeSet<String>,
    // Scopes opened by this uninterrupted stream of receipts. Their guard
    // keys cannot predate the scope. Any dropped guard invalidates the proof.
    fresh: BTreeSet<String>,
    bytes: usize,
    waiting: BTreeSet<String>,
    dependents: BTreeMap<String, Vec<String>>,
}

impl WorkingSet {
    pub fn new(budget: WorkingLimits) -> Self {
        Self {
            budget,
            ..Self::default()
        }
    }

    pub fn note_deadline(&mut self, deadline: Option<i64>) {
        self.deadline_hint = self.deadline_hint.into_iter().chain(deadline).min();
    }

    pub fn reset(&mut self, sequence: i64) {
        *self = Self {
            sequence,
            budget: self.budget,
            ..Self::default()
        };
    }

    pub fn get(&self, key: &RecordKey) -> Option<StoredRecord> {
        self.records.get(key).map(|(record, _)| record.clone())
    }

    pub fn waiting(&self, id: &str) -> bool {
        self.waiting.contains(id)
    }

    pub fn missing_guard(&self, key: &RecordKey) -> bool {
        key.family == RecordFamily::Guard && self.missing_guards.contains(&key.id)
    }

    pub fn covers_guards(&self, scope: &RecordKey) -> bool {
        scope.family == RecordFamily::Scope && self.fresh.contains(&scope.id)
    }

    fn forget_guards(&mut self) {
        for scope in std::mem::take(&mut self.fresh) {
            self.bytes -= scope.len() + 64;
        }
    }

    fn release_history(&mut self) {
        // Evict only rebuildable metadata. Active scopes, unfinished work
        // and dependency wakeups survive. A parent can still read a closed
        // child through the ordinary authoritative record path.
        self.forget_guards();
        for id in std::mem::take(&mut self.missing_guards) {
            self.bytes -= id.len() + 64;
        }
        self.records.retain(|_, (record, size)| {
            if record.final_record {
                self.bytes -= *size;
                false
            } else {
                true
            }
        });
    }

    // Only the absence of a durable guard is remembered. The expression
    // itself must still be evaluated against the current inputs on every probe.
    pub fn note_missing_guard(&mut self, key: &RecordKey, limits: &Limits) {
        let size = key.id.len().saturating_add(64);
        if key.family == RecordFamily::Guard
            && self.records.len() + self.missing_guards.len() < self.budget.records
            && self.bytes.saturating_add(size) <= limits.max_document_bytes.min(self.budget.bytes)
            && self.missing_guards.insert(key.id.clone())
        {
            self.bytes += size;
        }
    }

    pub fn defer(&mut self, dependent: &str, producer: &str) {
        if self.waiting.len() < self.budget.waiting && self.waiting.insert(dependent.to_owned()) {
            self.dependents
                .entry(producer.to_owned())
                .or_default()
                .push(dependent.to_owned());
        }
    }

    pub fn active_scopes(&self) -> BTreeMap<String, StoredRecord> {
        self.records
            .values()
            .filter(|(r, _)| r.key.family == RecordFamily::Scope && !r.final_record)
            .map(|(r, _)| (r.key.id.clone(), r.clone()))
            .collect()
    }

    pub fn scopes(&self) -> Vec<StoredRecord> {
        // The tick ignores terminal scopes. Keep their records addressable
        // for parents, without cloning their payload on every scheduler pass.
        self.records
            .values()
            .filter(|(r, _)| r.key.family == RecordFamily::Scope && !r.final_record)
            .map(|(r, _)| r.clone())
            .collect()
    }

    pub fn retain(&mut self, record: StoredRecord, limits: &Limits) -> bool {
        // Invalidate a miss even if the committed record is too large to cache.
        if record.key.family == RecordFamily::Guard && self.missing_guards.remove(&record.key.id) {
            self.bytes -= record.key.id.len() + 64;
        }
        let key = record.key.clone();
        if let Some((_, old_size)) = self.records.remove(&key) {
            self.bytes -= old_size;
        }
        let Ok(encoded) = cbor::encode(&record.payload, limits) else {
            return false;
        };
        let size = encoded
            .len()
            .saturating_add(key.id.len())
            .saturating_add(64);
        let ceiling = limits.max_document_bytes.min(self.budget.bytes);
        if self.bytes.saturating_add(size) > ceiling
            || self.records.len() + self.missing_guards.len() >= self.budget.records
        {
            self.release_history();
        }
        if self.records.len() + self.missing_guards.len() < self.budget.records
            && self.bytes.saturating_add(size) <= ceiling
        {
            self.bytes += size;
            self.records.insert(key, (record, size));
            true
        } else {
            false
        }
    }

    pub fn committed_batch(
        &mut self,
        start: i64,
        end: i64,
        steps: Vec<Vec<RecordWrite>>,
        limits: &Limits,
    ) {
        if self.sequence != start || start.checked_add(steps.len() as i64) != Some(end) {
            self.reset(0);
            return;
        }
        for (index, writes) in steps.into_iter().enumerate() {
            self.committed(start + index as i64 + 1, writes, limits);
        }
    }

    pub fn committed(&mut self, sequence: i64, writes: Vec<RecordWrite>, limits: &Limits) {
        if self.sequence.checked_add(1) != Some(sequence) {
            self.reset(0);
            return;
        }
        self.sequence = sequence;
        for write in writes {
            if !matches!(
                write.key.family,
                RecordFamily::Invocation | RecordFamily::Guard | RecordFamily::Scope
            ) {
                continue;
            }
            let Some(revision) = write.expected_revision.unwrap_or(0).checked_add(1) else {
                self.reset(0);
                return;
            };
            let record = StoredRecord {
                key: write.key,
                revision,
                final_record: write.final_record,
                payload: write.payload,
            };
            self.install_record(record, write.expected_revision.is_none(), limits);
        }
    }

    fn release_dependents(&mut self, record: &StoredRecord) {
        if record.key.family == RecordFamily::Invocation
            && let Some(dependents) = self.dependents.remove(&record.key.id)
        {
            for dependent in dependents {
                self.waiting.remove(&dependent);
            }
        }
    }

    fn install_record(&mut self, record: StoredRecord, created: bool, limits: &Limits) {
        self.release_dependents(&record);
        let family = record.key.family;
        let new_scope = family == RecordFamily::Scope && created && !record.final_record;
        let fresh = new_scope.then(|| record.key.id.clone());
        if family == RecordFamily::Scope && record.final_record && self.fresh.remove(&record.key.id)
        {
            self.bytes -= record.key.id.len() + 64;
        }
        self.store_record(record, fresh, limits);
    }

    fn store_record(&mut self, record: StoredRecord, fresh: Option<String>, limits: &Limits) {
        let family = record.key.family;
        if !self.retain(record, limits) {
            if family == RecordFamily::Scope {
                self.scopes_complete = false;
            } else if family == RecordFamily::Guard {
                self.forget_guards();
            }
        } else if let Some(id) = fresh {
            let size = id.len() + 64;
            if self.bytes.saturating_add(size) <= self.budget.bytes.min(limits.max_document_bytes)
                && self.fresh.insert(id)
            {
                self.bytes += size;
            }
        }
    }
}

pub(super) fn with<R>(f: impl FnOnce(&mut WorkingSet) -> R) -> Option<R> {
    WORKING
        .try_with(|cell| cell.borrow_mut().as_mut().map(f))
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    mod bounds;

    #[test]
    fn successive_commits_wake_only_dependents_and_gap_discards_all_hints() {
        let limits = Limits::default();
        let mut cache = WorkingSet::default();
        cache.reset(6);
        cache.defer("consumer", "producer");
        cache.defer("unrelated", "other");
        let key = RecordKey {
            family: RecordFamily::Invocation,
            id: "producer".into(),
        };
        cache.committed(
            7,
            vec![RecordWrite {
                key: key.clone(),
                expected_revision: Some(2),
                final_record: true,
                payload: cbor::Value::Null,
            }],
            &limits,
        );
        assert_eq!(cache.get(&key).unwrap().revision, 3);
        assert!(!cache.waiting("consumer"));
        assert!(cache.waiting("unrelated"));
        cache.committed(9, vec![], &limits);
        assert!(cache.get(&key).is_none());
        assert!(!cache.waiting("unrelated"));
    }
}
