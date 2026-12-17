use super::*;
mod bindings;
mod expressions;
use crate::{DocumentAnalysis, LinkageError as L, LinkedDocument};
use digest::Digest;

fn fields(nodes: Vec<Node>) -> DocumentFields {
    document(ScopeFields {
        nodes,
        ..Default::default()
    })
    .fields()
    .clone()
}

fn resource(name: &str, uri: &str, output: BuiltinType) -> (Node, McpBinding, JsonDocument) {
    let l = &Limits::default();
    let server = ServerIdentity::new(
        "prod".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        l,
    )
    .unwrap();
    let json = format!(r#"{{"name":"{name}","uri":"{uri}"}}"#);
    let descriptor = JsonDocument::new(json.as_bytes(), l).unwrap();
    let binding = McpBinding::new(
        server,
        descriptor.digest(),
        McpBindingKind::Resource {
            uri: "file:///data".into(),
        },
        l,
    )
    .unwrap();
    let mut node = NodeFields::new(
        name.parse().unwrap(),
        Operation::Mcp {
            binding: binding.digest(l).unwrap(),
            retry: RetryPolicy::no_retry(),
        },
    );
    node.outputs = ports("value", output);
    (Node::new(node, l).unwrap(), binding, descriptor)
}

#[test]
fn conflicting_resource_snapshots_locate_both_bindings_and_the_offending_descriptor() {
    let l = &Limits::default();
    let entry = |name| resource(name, "file:///data", BuiltinType::McpResourceResult);
    let (a, first, one) = entry("first");
    let (b, second, two) = entry("second");
    let mut f = fields(vec![a, b]);
    for (binding, snapshot) in [(first, one), (second, two)] {
        f.documents.insert(snapshot.digest(), snapshot);
        f.bindings.insert(binding.digest(l).unwrap(), binding);
    }
    let source = LinkedDocument::new(f, l).unwrap();
    assert_eq!(
        source.validate_mcp_descriptors(l),
        Err(L::ConflictingMcpSelection)
    );
    let source = source.document();
    let err = analyze_document(source.clone(), NativeSchemaOptions::default(), l)
        .err()
        .unwrap();
    let report = err.diagnostic(source, l).unwrap();
    assert_eq!(report.code, "C_MCP");
    let bindings = &source.fields().bindings;
    let (last, binding) = bindings.last_key_value().unwrap();
    assert_eq!(
        report.location.pointer.to_string(),
        format!("/bindings/{last}")
    );
    let related: Vec<_> = report
        .related_locations
        .iter()
        .map(|s| s.pointer.to_string())
        .collect();
    assert_eq!(
        related,
        [
            format!("/documents/{}", binding.descriptor()),
            format!("/bindings/{}", bindings.first_key_value().unwrap().0)
        ]
    );
}

#[test]
fn resource_linkage_requires_the_selected_descriptor_and_an_exact_result_port() {
    let l = &Limits::default();
    for (uri, ty) in [
        ("file:///other", BuiltinType::McpResourceResult),
        ("file:///data", BuiltinType::String),
        ("file:///data", BuiltinType::McpResourceResult),
    ] {
        let (node, binding, descriptor) = resource("read", uri, ty);
        let mut f = fields(vec![node]);
        f.bindings.insert(binding.digest(l).unwrap(), binding);
        f.documents.insert(descriptor.digest(), descriptor);
        let result = LinkedDocument::new(f, l);
        if uri == "file:///other" {
            assert!(matches!(result, Err(L::InvalidDescriptor(_))));
        } else if ty == BuiltinType::String {
            assert_eq!(result.unwrap_err(), L::McpInterfaceMismatch);
        } else {
            result.unwrap().validate_mcp_descriptors(l).unwrap();
        }
    }
}

#[test]
fn nested_interfaces_match_both_directions_and_every_carried_initializer() {
    let l = &Limits::default();
    let body = Scope::new(
        ScopeFields {
            inputs: ports("seed", BuiltinType::Boolean),
            outputs: ports("result", BuiltinType::String),
            carried: ports("state", BuiltinType::Boolean),
            ..Default::default()
        },
        l,
    )
    .unwrap();
    let id = body.digest(l).unwrap();
    let build = |name: Option<&str>| {
        let initializers = name
            .into_iter()
            .map(|name| (name.parse().unwrap(), "seed".parse().unwrap()))
            .collect();
        let mut node = NodeFields::new(
            "repeat".parse().unwrap(),
            Operation::Loop {
                body: id,
                initializers,
                until: Expression::literal(ScalarLiteral::Boolean(true)),
                max_iterations: 2,
            },
        );
        node.inputs = body.fields().inputs.clone();
        node.outputs = body.fields().outputs.clone();
        node
    };
    let link = |node| {
        let mut f = fields(vec![Node::new(node, l).unwrap()]);
        f.scopes.insert(id, body.clone());
        LinkedDocument::new(f, l)
    };
    let correct = build(Some("state"));
    link(correct.clone()).unwrap();
    for bad in [
        build(None),
        build(Some("other")),
        NodeFields {
            inputs: ports("seed", BuiltinType::String),
            ..correct.clone()
        },
        NodeFields {
            outputs: ports("result", BuiltinType::Boolean),
            ..correct
        },
    ] {
        assert_eq!(link(bad).unwrap_err(), L::ScopeInterfaceMismatch);
    }
}

#[test]
fn reached_libraries_check_signatures_even_for_uncalled_functions() {
    let l = &Limits::default();
    let id = Digest::from_bytes([5; 32]);
    let call = Expression::new(
        ExpressionKind::Call {
            function: FunctionId::Library {
                library: id,
                name: "used".parse().unwrap(),
            },
            arguments: vec![],
        },
        l,
    )
    .unwrap();
    let mut node = NodeFields::new("worker".parse().unwrap(), Operation::Eval(call));
    node.outputs = ports("value", BuiltinType::String);
    let mut f = fields(vec![Node::new(node, l).unwrap()]);
    let valid = FunctionSignature::new(
        vec![],
        vec![],
        Port::new(ValueType::builtin(BuiltinType::String), true),
        l,
    )
    .unwrap();
    let ty = ValueType::new(
        ValueTypeKind::Var("unknown".parse().unwrap()),
        TypeContext::Signature,
        l,
    )
    .unwrap();
    let signature = FunctionSignature::new(vec![], vec![], Port::new(ty, true), l).unwrap();
    let library = Library::new(
        "lib".into(),
        "1".into(),
        id,
        vec![
            ("unused".parse().unwrap(), signature),
            ("used".parse().unwrap(), valid),
        ],
        l,
    )
    .unwrap();
    f.libraries.insert(id, library);
    assert_eq!(
        LinkedDocument::new(f, l).unwrap_err(),
        L::Metadata(MetadataError::UndeclaredTypeVariable)
    );
}

#[test]
fn linkage_rejects_unused_templates_and_loop_state_on_the_root() {
    let l = &Limits::default();
    let mut f = fields(vec![]);
    let template = PromptTemplate::new(vec![], vec![], l).unwrap();
    f.templates.insert(template.digest(l).unwrap(), template);
    assert_eq!(
        LinkedDocument::new(f, l).unwrap_err(),
        L::UnreachableRecord("template")
    );
    let root = document(ScopeFields {
        carried: ports("state", BuiltinType::Boolean),
        ..Default::default()
    });
    assert_eq!(
        LinkedDocument::new(root.fields().clone(), l).unwrap_err(),
        L::Graph(GraphRecordError::InvalidScopeRole)
    );
}
