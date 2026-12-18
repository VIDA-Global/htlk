use super::*;
use htlk::runtime::inspection::{Cursor, Reference};
use htlk_executable::cbor;

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn bytes(values: Vec<Value>) -> Vec<u8> {
    cbor::encode(&Value::Array(values), &Limits::default()).unwrap()
}

fn reference(entity: Value) -> Vec<Value> {
    vec![
        text("htlk.inspection.reference.1"),
        text("store"),
        text("run"),
        Value::Integer(7),
        entity,
        Value::Null,
    ]
}

#[test]
fn canonical_entities_preserve_member_kind_and_positive_event_sequence() {
    let limits = Limits::default();
    let executable = text(&Digest::from_bytes([1; 32]).to_string());
    let scope = text(&Digest::from_bytes([2; 32]).to_string());
    for tag in ["node_definition", "edge_definition"] {
        let encoded = bytes(reference(Value::Array(vec![
            text(tag),
            executable.clone(),
            scope.clone(),
            text("name"),
        ])));
        let decoded = Reference::decode(&encoded, &limits).unwrap();
        assert_eq!(decoded.encode(&limits).unwrap(), encoded);
        assert!(matches!(
            (tag, decoded.entity()),
            ("node_definition", EntityId::NodeDefinition { .. })
                | ("edge_definition", EntityId::EdgeDefinition { .. })
        ));
    }
    let event = bytes(reference(Value::Array(vec![
        text("event"),
        Value::Integer(1),
    ])));
    assert_eq!(
        Reference::decode(&event, &limits).unwrap().entity(),
        &EntityId::Event(1)
    );
}

#[test]
fn malformed_identifiers_and_versions_cannot_be_reinterpreted_as_continuations() {
    let limits = Limits::default();
    let valid = reference(Value::Array(vec![text("run")]));
    for (index, value) in [
        (0, text("htlk.inspection.cursor.1")),
        (1, text("")),
        (2, Value::Null),
        (3, Value::Integer(-1)),
        (4, Value::Null),
        (4, Value::Array(vec![])),
        (4, Value::Array(vec![text("event"), Value::Integer(0)])),
        (4, Value::Array(vec![text("event"), text("1")])),
        (5, Value::Array(vec![text("wait")])),
    ] {
        let mut fields = valid.clone();
        fields[index] = value;
        assert_eq!(
            Reference::decode(&bytes(fields), &limits),
            Err(InspectionError::InvalidReference)
        );
    }
    let cursor = vec![
        text("htlk.inspection.cursor.1"),
        text("store"),
        Value::Integer(7),
        text(&Digest::from_bytes([9; 32]).to_string()),
        Value::Integer(0),
    ];
    Cursor::decode(&bytes(cursor.clone()), &limits).unwrap();
    for (index, value) in [
        (0, text("htlk.inspection.reference.1")),
        (3, text("invalid")),
        (4, Value::Integer(-1)),
    ] {
        let mut fields = cursor.clone();
        fields[index] = value;
        assert_eq!(
            Cursor::decode(&bytes(fields), &limits).unwrap_err(),
            InspectionError::InvalidCursor
        );
    }
}
