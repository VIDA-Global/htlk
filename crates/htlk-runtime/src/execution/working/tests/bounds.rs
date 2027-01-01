use super::*;
use cbor::Value;

fn write(family: RecordFamily, id: &str, payload: Value) -> RecordWrite {
    RecordWrite {
        key: RecordKey { family, id: id.into() },
        expected_revision: Some(1),
        final_record: false,
        payload,
    }
}

#[test]
fn only_new_live_scopes_cover_guards_and_closure_releases_the_proof() {
    let limits = Limits::default();
    let mut set = WorkingSet::default();
    let mut child = write(RecordFamily::Scope, "child", Value::Null);
    let existing = write(RecordFamily::Scope, "other", Value::Null);
    child.expected_revision = None;
    set.committed(1, vec![child.clone(), existing.clone()], &limits);
    assert!(set.covers_guards(&child.key));
    assert!(!set.covers_guards(&existing.key));
    child.expected_revision = Some(1);
    set.committed(2, vec![child.clone()], &limits);
    assert!(set.covers_guards(&child.key));
    child.expected_revision = Some(2);
    child.final_record = true;
    set.committed(3, vec![child.clone()], &limits);
    assert!(!set.covers_guards(&child.key));
    assert!(set.get(&child.key).unwrap().final_record);
    // Both records still fit, leaving exactly one negative guard's worth of room.
    set.budget.bytes = 2 * 70 + 69;
    let guard = write(RecordFamily::Guard, "probe", Value::Null);
    set.note_missing_guard(&guard.key, &limits);
    assert!(set.missing_guard(&guard.key));
    assert_eq!(set.bytes, set.budget.bytes);
}

#[test]
fn finished_scopes_leave_the_schedule_but_remain_readable_by_their_parents() {
    let mut set = WorkingSet::default();
    let mut child = write(RecordFamily::Scope, "child", Value::Bool(true));
    child.final_record = true;
    let key = child.key.clone();
    let parent = write(RecordFamily::Scope, "parent", Value::Null);
    set.committed(1, vec![parent, child], &Limits::default());
    let pending = set.scopes();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].key.id, "parent");
    assert_eq!(set.get(&key).unwrap().payload, Value::Bool(true));
}

#[test]
fn batch_installs_committed_changes_in_order_and_drops_all_hints_on_gaps() {
    let limits = Limits::default();
    let mut set = WorkingSet::default();
    set.reset(4);
    let first = write(RecordFamily::Invocation, "producer", Value::Null);
    let mut second = first.clone();
    second.expected_revision = Some(2);
    second.final_record = true;
    let guard = write(RecordFamily::Guard, "guard", Value::Bool(true));
    set.defer("waiting", "producer");
    set.note_missing_guard(&guard.key, &limits);
    set.note_missing_guard(&first.key, &limits);
    assert!(set.missing_guard(&guard.key));
    assert!(!set.missing_guard(&first.key));
    set.committed_batch(
        4,
        6,
        vec![vec![first], vec![second.clone(), guard.clone()]],
        &limits,
    );
    assert_eq!(set.sequence, 6);
    assert!(!set.waiting("waiting"));
    assert!(!set.missing_guard(&guard.key));
    assert!(set.get(&guard.key).is_some());
    assert_eq!(set.get(&second.key).unwrap().revision, 3);
    assert!(set.get(&second.key).unwrap().final_record);
    set.committed_batch(7, 8, vec![vec![]], &limits);
    assert!(set.get(&second.key).is_none());
    set.reset(4);
    set.note_missing_guard(&guard.key, &limits);
    set.committed_batch(4, 6, vec![vec![]], &limits);
    assert!(!set.missing_guard(&guard.key));
}

#[test]
fn negative_guard_entries_obey_both_budgets_and_never_hide_an_oversize_commit() {
    let limits = Limits::default();
    let guard = write(RecordFamily::Guard, "guard", Value::Bool(true));
    let other = write(RecordFamily::Guard, "other", Value::Null);
    let mut set = WorkingSet::new(WorkingLimits {
        waiting: 0,
        records: 1,
        bytes: 69,
    });
    set.note_missing_guard(&guard.key, &limits);
    set.note_missing_guard(&guard.key, &limits);
    set.note_missing_guard(&other.key, &limits);
    assert!(set.missing_guard(&guard.key));
    assert!(!set.missing_guard(&other.key));
    assert_eq!(set.bytes, 69);
    set.committed(1, vec![guard.clone()], &limits);
    assert_eq!(set.bytes, 0);
    assert!(!set.missing_guard(&guard.key));
    assert!(set.get(&guard.key).is_none());
    set.budget.bytes = 0;
    set.note_missing_guard(&other.key, &limits);
    assert!(!set.missing_guard(&other.key));
}

#[test]
fn live_and_negative_records_share_both_capacity_limits() {
    let limits = Limits::default();
    let mut set = WorkingSet::new(WorkingLimits {
        records: 3,
        bytes: 197,
        ..Default::default()
    });
    let missing = write(RecordFamily::Guard, "a", Value::Null);
    let mut done = write(RecordFamily::Guard, "b", Value::Null);
    done.final_record = true;
    let live = write(RecordFamily::Invocation, "c", Value::Null);
    set.note_missing_guard(&missing.key, &limits);
    set.committed(1, vec![done.clone(), live.clone()], &limits);
    // Two one-byte keys with null payloads and one key without a payload.
    assert_eq!(set.bytes, 197);
    assert!(set.missing_guard(&missing.key));
    assert!(set.get(&done.key).is_some());
    assert!(set.get(&live.key).is_some());
    // With space for bytes but no spare slots, a new invocation can only
    // enter by discarding rebuildable history. The active record must survive.
    set.budget.bytes = 1024;
    let extra = write(RecordFamily::Guard, "extra", Value::Null);
    set.note_missing_guard(&extra.key, &limits);
    assert!(!set.missing_guard(&extra.key));
    let next = write(RecordFamily::Invocation, "d", Value::Null);
    set.committed(2, vec![next.clone()], &limits);
    assert!(!set.missing_guard(&missing.key));
    assert!(set.get(&done.key).is_none());
    assert!(set.get(&live.key).is_some());
    assert!(set.get(&next.key).is_some());
    assert_eq!(set.bytes, 132);
    set.note_missing_guard(&missing.key, &limits);
    set.committed(3, vec![missing.clone()], &limits);
    assert!(!set.missing_guard(&missing.key));
    assert!(set.get(&missing.key).is_some());
    assert_eq!(set.bytes, 198);
}

#[test]
fn coordinator_reset_preserves_independent_cache_budgets() {
    let mut small = WorkingSet::new(WorkingLimits {
        waiting: 1,
        ..Default::default()
    });
    let mut other = WorkingSet::default();
    for cache in [&mut small, &mut other] {
        cache.reset(9);
        cache.defer("first", "producer");
        cache.defer("second", "producer");
        assert!(cache.waiting("first"));
    }
    assert!(!small.waiting("second"));
    assert!(other.waiting("second"));
}

#[test]
fn at_capacity_replacements_still_wake_dependents_and_new_work_remains_runnable() {
    let mut set = WorkingSet::new(WorkingLimits {
        waiting: 4096,
        records: 4096,
        ..Default::default()
    });
    let limits = Limits::default();
    for index in 0..4096 {
        let id = index.to_string();
        set.defer(&id, "0");
        set.defer(&id, "other");
        assert!(set.retain(
            StoredRecord {
                key: RecordKey {
                    family: RecordFamily::Invocation,
                    id
                },
                revision: 1,
                final_record: false,
                payload: Value::Null
            },
            &limits
        ));
    }
    set.defer("overflow", "0");
    assert!(!set.waiting("overflow"));
    let overflow = write(RecordFamily::Invocation, "other", Value::Null);
    let other = overflow.key.clone();
    set.committed(1, vec![overflow], &limits);
    assert!(set.get(&other).is_none());
    assert!(set.waiting("4095"));
    let replacement = write(RecordFamily::Invocation, "0", Value::Bool(true));
    let key = replacement.key.clone();
    set.committed(2, vec![replacement], &limits);
    assert_eq!(set.get(&key).unwrap().revision, 2);
    assert_eq!(set.get(&key).unwrap().payload, Value::Bool(true));
    assert!(!set.waiting("4095"));
    set.defer("overflow", "0");
    assert!(set.waiting("overflow"));
}

#[test]
fn uncacheable_scope_replacements_force_a_rescan_instead_of_reusing_stale_records() {
    let limits = Limits {
        max_document_bytes: 128,
        ..Default::default()
    };
    for value in [Value::Bytes(vec![0; 100]), Value::Bytes(vec![0; 129])] {
        let mut set = WorkingSet::default();
        set.committed(
            1,
            vec![write(RecordFamily::Scope, "root", Value::Null)],
            &limits,
        );
        set.scopes_complete = true;
        assert_eq!(set.scopes().len(), 1);
        set.committed(
            2,
            vec![write(RecordFamily::Guard, "guard", value.clone())],
            &limits,
        );
        assert!(set.scopes_complete);
        set.committed(3, vec![write(RecordFamily::Scope, "root", value)], &limits);
        assert!(set.scopes().is_empty());
        assert!(!set.scopes_complete);
        set.committed(
            4,
            vec![write(RecordFamily::Scope, "new", Value::Bool(true))],
            &limits,
        );
        assert_eq!(set.scopes()[0].key.id, "new");
    }
}

#[test]
fn unrelated_writes_leave_deadlines_intact_but_revision_overflow_invalidates_all_hints() {
    let limits = Limits::default();
    let mut set = WorkingSet::default();
    for deadline in [Some(9), Some(7), None, Some(8)] {
        set.note_deadline(deadline);
    }
    set.defer("child", "parent");
    let mut write = write(RecordFamily::Artifact, "parent", Value::Null);
    write.expected_revision = Some(i64::MAX);
    set.committed(1, vec![write.clone()], &limits);
    assert_eq!(set.sequence, 1);
    assert!(set.waiting("child"));
    assert_eq!(set.deadline_hint, Some(7));
    write.key.family = RecordFamily::Scope;
    set.committed(2, vec![write], &limits);
    assert_eq!(set.sequence, 0);
    assert!(!set.waiting("child"));
    assert_eq!(set.deadline_hint, None);
}

#[tokio::test]
async fn a_detached_projection_is_hidden_and_only_an_adjacent_receipt_advances_it() {
    let limits = Limits::default();
    let invocation = write(RecordFamily::Invocation, "leaf", Value::Null);
    for receipt in [12, 13] {
        let mut set = WorkingSet::default();
        set.reset(10);
        set.committed(11, vec![invocation.clone()], &limits);
        let key = &invocation.key;
        let (_, projection) = detached(Some(set), async {
            assert!(with(|set| set.get(key)).is_none());
            install(|set| set.committed(receipt, Vec::new(), &limits));
            assert!(with(|set| set.sequence).is_none());
        })
        .await;
        let projection = projection.unwrap();
        assert_eq!(projection.get(key).is_some(), receipt == 12);
        assert_eq!(
            projection.sequence,
            if receipt == 12 {
                12
            } else {
                0
            }
        );
    }
}

#[test]
fn guard_coverage_expires_when_any_guard_is_lost_or_a_gap_is_seen() {
    let limits = Limits::default();
    let mut set = WorkingSet::new(WorkingLimits {
        bytes: 512,
        ..Default::default()
    });
    let mut scope = write(RecordFamily::Scope, "child", Value::Null);
    scope.expected_revision = None;
    set.committed(1, vec![scope.clone()], &limits);
    assert!(set.covers_guards(&scope.key));
    let mut first = write(RecordFamily::Guard, "first", Value::Null);
    first.final_record = true;
    set.committed(2, vec![first.clone()], &limits);
    assert!(set.covers_guards(&scope.key));
    assert!(set.get(&first.key).is_some());
    let absent = write(RecordFamily::Guard, "absent", Value::Null);
    set.note_missing_guard(&absent.key, &limits);
    assert!(set.missing_guard(&absent.key));
    set.committed(
        3,
        vec![write(
            RecordFamily::Guard,
            "large",
            Value::Bytes(vec![5; 500]),
        )],
        &limits,
    );
    assert!(!set.covers_guards(&scope.key));
    assert!(set.get(&first.key).is_none());
    assert!(set.get(&scope.key).is_some());
    assert!(!set.missing_guard(&absent.key));
    // Only the live scope's record remains. All the space occupied by
    // the proof, the negative lookup and the completed guard is reusable.
    assert_eq!(set.bytes, 64 + "child".len() + 1);
    let available = set.budget.bytes - set.bytes;
    let exact = write(
        RecordFamily::Guard,
        &"a".repeat(available - 64),
        Value::Null,
    );
    set.note_missing_guard(&exact.key, &limits);
    assert!(set.missing_guard(&exact.key));
    assert_eq!(set.bytes, set.budget.bytes);
    set.committed(5, Vec::new(), &limits);
    assert_eq!(set.sequence, 0);
}
