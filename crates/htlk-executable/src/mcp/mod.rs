//! Canonical tool policies and independent result admission.

pub(crate) mod policy;
pub(crate) mod result;

#[test]
fn extraction_selector_wire_tags_and_numeric_boundaries_are_unambiguous() {
    use crate::{
        CandidateSelection, ExtractionPolicy,
        cbor::{Limits, Value},
    };
    let limits = Limits::default();
    let mut policy = ExtractionPolicy::default();
    for (selection, fields) in [
        (
            CandidateSelection::Unique,
            vec![Value::Text("unique".into())],
        ),
        (
            CandidateSelection::Block(u32::MAX),
            vec![Value::Text("block".into()), Value::Integer(4_294_967_295)],
        ),
        (
            CandidateSelection::Candidate("candidate_0".into()),
            vec![
                Value::Text("candidate".into()),
                Value::Text("candidate_0".into()),
            ],
        ),
    ] {
        policy.selection = selection;
        let value = policy.to_value(&limits).unwrap();
        let Value::Map(record) = &value else {
            panic!("expected policy map")
        };
        assert_eq!(record.get("selection"), Some(&Value::Array(fields)));
        assert_eq!(
            ExtractionPolicy::from_value(&value, &limits).unwrap(),
            policy
        );
    }
    for id in [
        "candidate_",
        "candidate_00",
        "candidate_+1",
        "candidate_4294967296",
    ] {
        policy.selection = CandidateSelection::Candidate(id.into());
        assert!(policy.to_value(&limits).is_err());
    }
}
