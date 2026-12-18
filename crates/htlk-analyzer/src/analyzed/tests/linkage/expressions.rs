use super::*;

fn evaluation(kind: ExpressionKind) -> DocumentFields {
    let l = &Limits::default();
    let expression = Expression::new(kind, l).unwrap();
    let mut node = NodeFields::new("worker".parse().unwrap(), Operation::Eval(expression));
    node.outputs = ports("value", BuiltinType::String);
    fields(vec![Node::new(node, l).unwrap()])
}

#[test]
fn named_render_arguments_link_by_name_and_count_before_visiting_children() {
    let l = &Limits::default();
    let name = || "title".parse().unwrap();
    let port = Port::new(ValueType::builtin(BuiltinType::String), true);
    let definition =
        PromptTemplate::new(vec![(name(), port)], vec![TemplatePart::Slot(name())], l).unwrap();
    let template = definition.digest(l).unwrap();
    let render = |arg: Option<&str>, value: Expression| {
        let arguments = arg
            .into_iter()
            .map(|key| (key.parse().unwrap(), value.clone()))
            .collect();
        let mut f = evaluation(ExpressionKind::Render {
            template,
            arguments,
        });
        f.templates.insert(template, definition.clone());
        LinkedDocument::new(f, l)
    };
    let valid = Expression::literal(ScalarLiteral::String("subject".into()));
    render(Some("title"), valid.clone()).unwrap();
    assert_eq!(render(None, valid).unwrap_err(), L::TemplateArguments);
    let missing = Expression::new(
        ExpressionKind::FunctionRef {
            library: Digest::from_bytes([42; 32]),
            name: "missing".parse().unwrap(),
        },
        l,
    )
    .unwrap();
    assert_eq!(
        render(Some("other"), missing.clone()).unwrap_err(),
        L::TemplateArguments
    );
    assert_eq!(
        render(Some("title"), missing).unwrap_err(),
        L::MissingRecord("library")
    );
}

#[test]
fn callable_references_do_not_supply_a_call_arity() {
    let l = &Limits::default();
    let library = Digest::from_bytes([42; 32]);
    let name = || "format".parse().unwrap();
    let output = Port::new(ValueType::builtin(BuiltinType::String), true);
    let signature = FunctionSignature::new(vec![], vec![output.clone()], output, l).unwrap();
    let manifest = Library::new(
        "lib".into(),
        "1".into(),
        library,
        vec![(name(), signature)],
        l,
    )
    .unwrap();
    let link = |kind| {
        let mut f = evaluation(kind);
        f.libraries.insert(library, manifest.clone());
        LinkedDocument::new(f, l)
    };
    let call = |arguments| ExpressionKind::Call {
        function: FunctionId::Library {
            library,
            name: name(),
        },
        arguments,
    };
    link(call(vec![Expression::literal(ScalarLiteral::String(
        "value".into(),
    ))]))
    .unwrap();
    assert_eq!(link(call(vec![])).unwrap_err(), L::FunctionArity);
    link(ExpressionKind::FunctionRef {
        library,
        name: name(),
    })
    .unwrap();
    assert_eq!(
        link(ExpressionKind::FunctionRef {
            library,
            name: "unknown".parse().unwrap()
        })
        .unwrap_err(),
        L::MissingRecord("function")
    );
}

#[test]
fn scope_input_types_require_a_pinned_and_reachable_schema() {
    let l = &Limits::default();
    let schema = JsonDocument::new(br#"{"type":"string"}"#, l).unwrap();
    let id = schema.digest();
    let ty = ValueType::new(ValueTypeKind::Schema(id), TypeContext::Value, l).unwrap();
    let inputs = PortTable::new(vec![("value".parse().unwrap(), Port::new(ty, true))], l).unwrap();
    let mut f = document(ScopeFields {
        inputs,
        ..Default::default()
    })
    .fields()
    .clone();
    assert_eq!(
        LinkedDocument::new(f.clone(), l).unwrap_err(),
        L::MissingRecord("type schema document")
    );
    f.documents.insert(id, schema);
    assert_eq!(
        LinkedDocument::new(f, l).unwrap_err(),
        L::UnreachedSchemaType
    );
}
