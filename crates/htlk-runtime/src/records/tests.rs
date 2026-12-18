use super::*;
use htlk_executable::{BuiltinType, Port, ValueType};

#[test]
fn union_charges_each_distinct_label_once_in_canonical_order() {
    // One array header and three one-byte text strings with their headers.
    let limits = Limits {
        max_document_bytes: 7,
        ..Limits::default()
    };
    let left = SecurityLabels::new(vec!["a".into(), "c".into()], &limits).unwrap();
    let right = SecurityLabels::new(vec!["a".into(), "b".into()], &limits).unwrap();
    let short = Limits {
        max_document_bytes: 6,
        ..limits
    };
    for (a, b) in [(&left, &right), (&right, &left)] {
        assert_eq!(a.union(b, &limits).unwrap().as_slice(), ["a", "b", "c"]);
        assert!(matches!(
            a.union(b, &short),
            Err(RuntimeRecordError::Encoding(_))
        ));
    }
}

#[test]
fn stored_invocation_outcomes_are_closed_and_retries_never_reopen_them() {
    use InvocationStatus::*;
    let states = [Pending, Active, Succeeded, Failed, Skipped, Cancelled];
    assert_eq!(
        states.map(InvocationStatus::as_str),
        [
            "pending",
            "active",
            "succeeded",
            "failed",
            "skipped",
            "cancelled"
        ]
    );
    for state in states {
        let successors = states
            .into_iter()
            .filter(|next| state.can_transition_to(*next))
            .collect::<Vec<_>>();
        assert_eq!(state.is_terminal(), successors.is_empty());
        match state {
            Pending => assert_eq!(successors, [Active, Failed, Skipped, Cancelled]),
            Active => assert_eq!(successors, [Succeeded, Failed, Cancelled]),
            _ => assert!(successors.is_empty()),
        }
    }
}

fn ports(required: bool) -> PortTable {
    let port = Port::new(ValueType::builtin(BuiltinType::Boolean), required);
    PortTable::new(vec![("answer".parse().unwrap(), port)], &Limits::default()).unwrap()
}

fn absence() -> InputManifest {
    let limits = &Limits::default();
    let influence = SecurityLabels::new(vec!["decision".into()], limits).unwrap();
    InputManifest::freeze(
        &ports(false),
        vec![("answer".parse().unwrap(), ManifestEntry::Absent)],
        influence,
        limits,
    )
    .unwrap()
}

#[test]
fn absent_checkpoint_retains_control_labels_and_requires_the_original_optional_port() {
    let limits = &Limits::default();
    let frozen = absence();
    let bytes = frozen.encode(limits).unwrap();
    let restored = InputManifest::decode(&bytes, &ports(false), limits).unwrap();
    assert_eq!(restored.influence_labels().as_slice(), ["decision"]);
    assert_eq!(restored, frozen);
    assert_eq!(
        InputManifest::decode(&bytes, &ports(true), limits),
        Err(RuntimeRecordError::Manifest)
    );
    let wrong = vec![("private_port".parse().unwrap(), ManifestEntry::Absent)];
    let error =
        InputManifest::freeze(&ports(false), wrong, SecurityLabels::default(), limits).unwrap_err();
    assert_eq!(error, RuntimeRecordError::Manifest);
    assert!(error.to_string().contains("manifest"));
    assert!(!error.to_string().contains("private_port"));
}

#[test]
fn matching_input_hash_cannot_authorize_extra_or_unsettled_absence_fields() {
    let limits = &Limits::default();
    let frozen = absence();
    let map = |entries| Value::Map(Map::try_from_entries(entries).unwrap());
    for state in ["pending", "value", "absent"] {
        let mut fields = vec![("state".into(), Value::Text(state.into()))];
        if state == "absent" {
            fields.push(("artifact_id".into(), Value::Null));
        }
        let record = map(vec![
            ("record_version".into(), Value::Text("0.1".into())),
            (
                "input_hash".into(),
                Value::Text(frozen.input_hash().to_string()),
            ),
            (
                "influence_labels".into(),
                frozen.influence_labels().to_value(limits).unwrap(),
            ),
            ("entries".into(), map(vec![("answer".into(), map(fields))])),
        ]);
        let bytes = cbor::encode(&record, limits).unwrap();
        assert_eq!(
            InputManifest::decode(&bytes, &ports(false), limits),
            Err(RuntimeRecordError::Manifest)
        );
    }
}
