use super::*;

#[test]
fn cancellation_reaches_descendants_even_when_every_child_precedes_its_parent() {
    let record = |family, id, field, parent: &str| StoredRecord {
        key: key(family, id),
        revision: 1,
        final_record: false,
        payload: object([(field, Value::Text(parent.into()))]).unwrap(),
    };
    let scope = |id, parent| record(RecordFamily::Scope, id, "parent_invocation", parent);
    let node = |id, parent| record(RecordFamily::Invocation, id, "scope_instance_id", parent);
    let mut scopes = [
        scope("leaf", "inner"),
        scope("middle", "outer"),
        scope("branch", "selected"),
        scope("sibling", "other"),
    ];
    let nodes = [
        node("inner", "middle"),
        node("outer", "branch"),
        node("selected", "root"),
        node("other", "root"),
    ];
    let expected = BTreeSet::from(["branch".into(), "middle".into(), "leaf".into()]);
    for target in [
        Target::Invocation("selected".into()),
        Target::Scope("branch".into()),
    ] {
        assert_eq!(target.affected(&scopes, &nodes).unwrap(), expected);
        scopes.reverse();
        assert_eq!(target.affected(&scopes, &nodes).unwrap(), expected);
    }
}
