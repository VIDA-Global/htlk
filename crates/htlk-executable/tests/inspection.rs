//! Independent wire and node contract tests for native inspection.
use htlk_executable::cbor::Map;
use htlk_executable::{
    InspectionQuery, Node, NodeFields, Operation, PortTable,
    cbor::{Limits, Value},
};

#[test]
fn changing_only_the_wire_selector_cannot_supply_or_remove_target_authority() {
    let limits = Limits::default();
    let mut fields = NodeFields::new(
        "pin".parse().unwrap(),
        Operation::Inspect(InspectionQuery::OpenSnapshot),
    );
    (fields.inputs, fields.outputs) = InspectionQuery::OpenSnapshot.ports(&limits).unwrap();
    assert!(fields.inputs.get("run_id").unwrap().required());
    let node = Node::new(fields, &limits).unwrap();
    let Value::Map(original) = node.to_value(&limits).unwrap() else {
        panic!()
    };
    let forged = Map::try_from_entries(original.iter().map(|(key, value)| {
        let value = match key {
            "operation" => Value::Array(vec![
                Value::Text("inspect".into()),
                Value::Text("open_caller".into()),
            ]),
            _ => value.clone(),
        };
        (key.to_owned(), value)
    }))
    .unwrap();
    assert!(Node::from_value(&Value::Map(forged), &limits).is_err());
}

#[test]
fn inspection_discriminants_and_interfaces_are_closed() {
    let limits = Limits::default();
    let text = |s: &str| Value::Text(s.into());
    for fields in [
        vec![text("inspect"), text("grant")],
        vec![text("inspect"), text("open_snapshot"), text("caller")],
        vec![text("inspect"), Value::Integer(1)],
    ] {
        assert!(Operation::from_value(&Value::Array(fields), &limits).is_err());
    }
    for name in [
        "list_runs",
        "open_snapshot",
        "open_caller",
        "refresh_snapshot",
        "list_entities",
        "inspect_entity",
        "select",
        "follow_relations",
        "read_content",
        "read_original_artifact",
        "read_history",
        "read_changes",
        "resolve_reference",
    ] {
        let wire = Value::Array(vec![text("inspect"), text(name)]);
        let operation = Operation::from_value(&wire, &limits).unwrap();
        assert_eq!(operation.to_value(&limits).unwrap(), wire);
        let mut fields = NodeFields::new("observe".parse().unwrap(), operation);
        (fields.inputs, fields.outputs) = InspectionQuery::parse(name)
            .unwrap()
            .ports(&limits)
            .unwrap();
        Node::new(fields.clone(), &limits).unwrap();
        fields.outputs = PortTable::default();
        assert!(Node::new(fields, &limits).is_err());
    }
}
