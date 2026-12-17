use super::*;
use crate::{LinkageError as L, ScopeGraphRequest, verify_scope_graph};
use digest::Digest;

#[test]
fn linkage_families_keep_typed_causes_separate_from_public_codes() {
    let cause = MetadataError::UndeclaredTypeVariable;
    let error = L::Metadata(cause.clone());
    assert_eq!(error.source().unwrap().downcast_ref(), Some(&cause));
    let mcp = crate::McpValidationError::ToolResult;
    let protocol = L::Mcp(mcp.clone());
    assert_eq!(protocol.source().unwrap().downcast_ref(), Some(&mcp));
    for (error, code) in [
        (error, "C_LIBRARY"),
        (L::FunctionArity, "C_LIBRARY"),
        (L::TemplateArguments, "C_PROMPT"),
        (L::UnreachedSchemaType, "C_TYPE"),
        (
            L::StructuralLimitExceeded {
                limit: crate::StructuralLimit::ScopeDepth,
                maximum: 1,
            },
            "C_POLICY",
        ),
        (L::SchemaRootMismatch, "C_SCHEMA"),
        (protocol, "C_MCP"),
        (
            L::Expression(ExpressionError::TemplateParameterMismatch),
            "C_SCOPE",
        ),
        (L::AllocationFailed, "C_SERIALIZATION"),
    ] {
        assert_eq!(error.diagnostic_code(), code);
    }
}

fn application(library: Digest, template: Digest, limits: &Limits) -> Scope {
    let render = Expression::new(
        ExpressionKind::Render {
            template,
            arguments: vec![],
        },
        limits,
    )
    .unwrap();
    let call = Expression::new(
        ExpressionKind::Call {
            function: FunctionId::Library {
                library,
                name: "combine".parse().unwrap(),
            },
            arguments: vec![render.clone(), render],
        },
        limits,
    )
    .unwrap();
    let mut node = NodeFields::new("compute".parse().unwrap(), Operation::Eval(call));
    node.outputs = ports("value", BuiltinType::String);
    let edge = Edge::new(
        "publish".parse().unwrap(),
        EdgeSource::Output {
            node: node.id.clone(),
            port: "value".parse().unwrap(),
        },
        EdgeDestination::Output("result".parse().unwrap()),
    );
    Scope::new(
        ScopeFields {
            nodes: vec![Node::new(node, limits).unwrap()],
            edges: vec![edge],
            outputs: ports("result", BuiltinType::String),
            ..Default::default()
        },
        limits,
    )
    .unwrap()
}

#[test]
fn repeated_render_dependencies_are_admitted_once_per_expression_environment() {
    let limits = Limits {
        max_document_bytes: 64 * 1024,
        ..Default::default()
    };
    let source = document(ScopeFields::default());
    let admitted = analyze_document(source, NativeSchemaOptions::default(), &limits).unwrap();
    let template = PromptTemplate::new(
        vec![],
        vec![TemplatePart::Text("x".repeat(40 * 1024))],
        &limits,
    )
    .unwrap();
    let td = template.digest(&limits).unwrap();
    let key = Digest::from_bytes([9; 32]);
    let port = Port::new(ValueType::builtin(BuiltinType::String), true);
    let signature =
        FunctionSignature::new(vec![], vec![port.clone(), port.clone()], port, &limits).unwrap();
    let library = Library::new(
        "test".into(),
        "1".into(),
        key,
        vec![("combine".parse().unwrap(), signature)],
        &limits,
    )
    .unwrap();
    let scope = application(key, td, &limits);
    let libraries = [(key, library)].into();
    let templates = [(td, template)].into();
    let verify = |libraries, templates| {
        verify_scope_graph(ScopeGraphRequest {
            scope: &scope,
            role: ScopeContext::Ordinary,
            until: None,
            libraries,
            templates,
            schemas: admitted.schemas(),
            limits: &limits,
        })
    };
    let empty_libs = Default::default();
    let empty_templates = Default::default();
    for result in [
        verify(&empty_libs, &templates),
        verify(&libraries, &empty_templates),
    ] {
        assert_eq!(
            result.unwrap_err().kind,
            crate::ScopeVerificationErrorKind::UnknownReference
        );
    }
    let plan = verify(&libraries, &templates).unwrap();
    let site = crate::ExpressionSite::Eval("compute".parse().unwrap());
    let env = plan.environment(&site).unwrap();
    assert_eq!(env.templates, templates);
    assert_eq!(env.libraries, libraries);
}
