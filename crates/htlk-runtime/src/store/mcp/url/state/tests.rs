use super::*;

#[test]
fn protection_and_evidence_obey_the_same_inclusive_eighth_of_document_limit() {
    let original = SecurityLabels::new(vec!["private".into()], &Limits::default()).unwrap();
    let encoded = protection(&original, &Limits::default()).unwrap();
    let exact = Limits {
        max_document_bytes: 8 * encoded.len(),
        ..Default::default()
    };
    let short = Limits {
        max_document_bytes: exact.max_document_bytes - 1,
        ..Default::default()
    };
    assert_eq!(protection(&original, &exact).unwrap(), encoded);
    assert_eq!(labels(&encoded, &exact).unwrap(), original);
    bounded(&encoded, &exact).unwrap();
    assert_eq!(protection(&original, &short), Err(StoreError::Invalid));
    assert_eq!(labels(&encoded, &short), Err(StoreError::Corrupt));
    assert_eq!(bounded(&encoded, &short), Err(StoreError::Invalid));
}

#[test]
fn malformed_origin_is_not_an_independent_host_interaction() {
    let limits = Limits::default();
    assert_eq!(decode_origin(None, &limits).unwrap(), None);
    for value in [
        Value::Null,
        Value::Array(vec![]),
        Value::Array(vec![Value::Text("wrong".into()); 3]),
    ] {
        let bytes = cbor::encode(&value, &limits).unwrap();
        assert_eq!(
            decode_origin(Some(&bytes), &limits),
            Err(StoreError::Corrupt)
        );
    }
}
