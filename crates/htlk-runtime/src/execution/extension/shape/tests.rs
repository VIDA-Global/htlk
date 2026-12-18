use super::*;
#[cfg(feature = "sqlite")]
mod checkpoints;
#[cfg(feature = "sqlite")]
mod inputs;
#[cfg(feature = "sqlite")]
mod mounting;
use htlk_executable::{
    BuiltinType, DocumentFields, Edge, EngineIdentity, ExecutionProfile, NodeFields, Port,
    PortTable, ScalarLiteral, ScopeFields, ValueType, cbor::Limits,
};

fn ports() -> PortTable {
    PortTable::new(
        vec![(
            "value".parse().unwrap(),
            Port::new(ValueType::builtin(BuiltinType::Boolean), true),
        )],
        &Limits::default(),
    )
    .unwrap()
}

fn definition(fields: ScopeFields) -> Scope {
    Scope::new(fields, &Limits::default()).unwrap()
}

fn document(policy: u8, scopes: &[&Scope]) -> CanonicalDocument {
    let l = Limits::default();
    let core = Digest::from_bytes([0; 32]);
    let engine = EngineIdentity::new("test".into(), "1".into(), "1".into(), core, &l).unwrap();
    let profile = ExecutionProfile::new(
        core,
        engine.clone(),
        engine.clone(),
        engine,
        Digest::from_bytes([policy; 32]),
        &l,
    )
    .unwrap();
    let mut fields =
        DocumentFields::new("test.join".into(), profile, scopes[0].digest(&l).unwrap());
    for s in scopes {
        fields.scopes.insert(s.digest(&l).unwrap(), (*s).clone());
    }
    CanonicalDocument::new(fields, &l).unwrap()
}

fn operand_node(name: &str, scope: &Scope) -> NodeFields {
    let mut n = NodeFields::new(
        name.parse().unwrap(),
        Operation::Scope(scope.digest(&Limits::default()).unwrap()),
    );
    n.inputs = scope.fields().inputs.clone();
    n.outputs = scope.fields().outputs.clone();
    n
}

fn node(fields: NodeFields) -> Node {
    Node::new(fields, &Limits::default()).unwrap()
}

fn wire(id: &str, from: &str, to: &str) -> Edge {
    let port = || "value".parse().unwrap();
    Edge::new(
        id.parse().unwrap(),
        EdgeSource::Output {
            node: from.parse().unwrap(),
            port: port(),
        },
        EdgeDestination::Input {
            node: to.parse().unwrap(),
            port: port(),
        },
    )
}

fn rejected(old: &CanonicalDocument, new: &CanonicalDocument) {
    assert_eq!(shape(old, new).unwrap_err().code(), FailureCode::Extension);
}

#[test]
fn only_the_unfed_operand_can_reuse_an_existing_scope_instance() {
    let body = definition(ScopeFields {
        inputs: ports(),
        outputs: ports(),
        ..Default::default()
    });
    let old = document(1, &[&body]);
    let wrapper = |edges| {
        definition(ScopeFields {
            nodes: ["first", "second"]
                .map(|name| node(operand_node(name, &body)))
                .to_vec(),
            edges,
            ..Default::default()
        })
    };
    for (source, target) in [("first", "second"), ("second", "first")] {
        let root = wrapper(vec![wire("forward", source, target)]);
        let joined = document(1, &[&root, &body]);
        let (_, preserved) = shape(&old, &joined).unwrap();
        assert_eq!(preserved.len(), 1);
        assert_eq!(preserved[0].id().as_str(), source);
        rejected(&old, &document(2, &[&root, &body]));
    }
    for edges in [
        vec![wire("self_edge", "first", "first")],
        vec![wire("a", "first", "second"), wire("b", "first", "second")],
        vec![wire("a", "first", "second"), wire("b", "second", "first")],
        vec![
            wire("a", "second", "first")
                .with_guard(Expression::literal(ScalarLiteral::Boolean(false))),
        ],
    ] {
        rejected(&old, &document(1, &[&wrapper(edges), &body]));
    }
}

#[test]
fn wrappers_cannot_redeclare_operand_interfaces_or_introduce_local_execution() {
    let body = definition(ScopeFields::default());
    let old = document(1, &[&body]);
    let first = node(operand_node("first", &body));
    let second = operand_node("second", &body);
    let root = ScopeFields {
        nodes: vec![first.clone(), node(second.clone())],
        ..Default::default()
    };
    shape(&old, &document(1, &[&definition(root.clone()), &body])).unwrap();
    let deny = |fields| rejected(&old, &document(1, &[&definition(fields), &body]));
    deny(ScopeFields {
        nodes: vec![first.clone()],
        ..Default::default()
    });
    deny(ScopeFields {
        carried: ports(),
        ..root.clone()
    });
    let no = Expression::literal(ScalarLiteral::Boolean(false));
    deny(ScopeFields {
        preconditions: no.clone(),
        ..root.clone()
    });
    deny(ScopeFields {
        postconditions: no.clone(),
        ..root.clone()
    });
    let timeout = ExecutionLimits::new().with_timeout_ms(10).unwrap();
    deny(ScopeFields {
        limits: timeout.clone(),
        ..root.clone()
    });
    for changed in [
        NodeFields {
            inputs: ports(),
            ..second.clone()
        },
        NodeFields {
            outputs: ports(),
            ..second.clone()
        },
        NodeFields {
            guard: no.clone(),
            ..second.clone()
        },
        NodeFields {
            preconditions: no.clone(),
            ..second.clone()
        },
        NodeFields {
            postconditions: no.clone(),
            ..second.clone()
        },
        NodeFields {
            limits: timeout,
            ..second.clone()
        },
        NodeFields {
            operation: Operation::Eval(no),
            outputs: ports(),
            ..second
        },
    ] {
        deny(ScopeFields {
            nodes: vec![first.clone(), node(changed)],
            ..Default::default()
        });
    }
}
