use super::*;
use McpBindingKind as Kind;

fn link(
    kind: Kind,
    descriptor: &str,
    arguments: ValueType,
    schemas: Vec<JsonDocument>,
) -> Result<LinkedDocument, L> {
    let limits = &Limits::default();
    let server = ServerIdentity::new(
        "prod".into(),
        McpTransport::Stdio,
        "server".into(),
        "1".into(),
        limits,
    )
    .unwrap();
    let output = match kind {
        Kind::Tool { .. } => BuiltinType::McpToolResult,
        Kind::Prompt { .. } => BuiltinType::McpPromptResult,
        _ => BuiltinType::McpResourceResult,
    };
    let doc = JsonDocument::new(descriptor.as_bytes(), limits).unwrap();
    let binding = McpBinding::new(server, doc.digest(), kind, limits).unwrap();
    let id = binding.digest(limits).unwrap();
    let mut n = NodeFields::new(
        "invoke".parse().unwrap(),
        Operation::Mcp {
            binding: id,
            retry: RetryPolicy::no_retry(),
        },
    );
    n.inputs = PortTable::new(
        vec![("arguments".parse().unwrap(), Port::new(arguments, true))],
        limits,
    )
    .unwrap();
    n.outputs = ports("value", output);
    let mut f = fields(vec![Node::new(n, limits).unwrap()]);
    f.bindings.insert(id, binding);
    f.documents.insert(doc.digest(), doc);
    for schema in schemas {
        f.schema_uris.insert(
            crate::embedded_schema_base(&schema, limits).unwrap(),
            schema.digest(),
        );
        f.documents.insert(schema.digest(), schema);
    }
    LinkedDocument::new(f, limits)
}

fn arguments(entries: &[(&str, BuiltinType, bool)]) -> ValueType {
    let fields = entries
        .iter()
        .map(|(key, t, required)| ((*key).into(), Port::new(ValueType::builtin(*t), *required)))
        .collect();
    ValueType::new(
        ValueTypeKind::Record(fields),
        TypeContext::Value,
        &Limits::default(),
    )
    .unwrap()
}

#[test]
fn prompt_optional_arguments_are_not_interchangeable_with_required_template_variables() {
    use BuiltinType::{Integer, String};
    let prompt = Kind::Prompt {
        name: "read".into(),
    };
    let template = Kind::Template {
        uri_template: "file:///{path}".into(),
    };
    let prompt_doc = r#"{"name":"read","arguments":[{"name":"path"}]}"#;
    let template_doc = r#"{"name":"read","uriTemplate":"file:///{path}"}"#;
    for (fields, prompt_ok, template_ok) in [
        (vec![("path", String, false)], true, false),
        (vec![("path", String, true)], false, true),
        (vec![("path", Integer, false)], false, false),
        (vec![("Path", String, false)], false, false),
        (vec![], false, false),
    ] {
        for (kind, doc, accepted) in [
            (&prompt, prompt_doc, prompt_ok),
            (&template, template_doc, template_ok),
        ] {
            let result = link(kind.clone(), doc, arguments(&fields), vec![]);
            if accepted {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err(), L::McpInterfaceMismatch);
            }
        }
    }
    let resource = Kind::Resource {
        uri: "file:///data".into(),
    };
    let result = link(
        resource,
        r#"{"name":"read","uri":"file:///data"}"#,
        arguments(&[]),
        vec![],
    );
    assert_eq!(result.unwrap_err(), L::McpInterfaceMismatch);
}

#[test]
fn tool_descriptor_must_match_the_pinned_schema_even_with_a_well_typed_argument_port() {
    let limits = &Limits::default();
    let schema = JsonDocument::new(br#"{"type":"object"}"#, limits).unwrap();
    let kind = Kind::Tool {
        name: "read".into(),
        input_schema: schema.digest(),
        output_schema: None,
        result_policy: Box::default(),
    };
    let port = ValueType::new(
        ValueTypeKind::Schema(schema.digest()),
        TypeContext::Value,
        limits,
    )
    .unwrap();
    let verify = |doc| link(kind.clone(), doc, port.clone(), vec![schema.clone()]);
    verify(r#"{"name":"read","inputSchema":{"type":"object"}}"#).unwrap();
    for (doc, error) in [
        (
            r#"{"name":"read","inputSchema":false}"#,
            L::InvalidDescriptor("inputSchema"),
        ),
        (
            r#"{"name":"read","inputSchema":{"type":"object","required":["path"]}}"#,
            L::ToolSchemaMismatch("inputSchema"),
        ),
        (
            r#"{"name":"read","inputSchema":{"type":"object"},"outputSchema":{}}"#,
            L::ToolSchemaMismatch("outputSchema"),
        ),
        (
            r#"{"name":"Read","inputSchema":{"type":"object"}}"#,
            L::InvalidDescriptor("name"),
        ),
    ] {
        assert_eq!(verify(doc).unwrap_err(), error);
    }
}
