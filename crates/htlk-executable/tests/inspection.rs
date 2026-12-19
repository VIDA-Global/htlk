//! Independent wire and node contract tests for native inspection.
use htlk_executable::{
    InspectionQuery, Node, NodeFields, Operation, PortTable,
    cbor::{Limits, Value},
};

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
