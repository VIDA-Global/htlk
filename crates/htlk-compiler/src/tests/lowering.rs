use super::*;
mod closure;
mod loops;

#[test]
fn unused_declarations_still_obey_namespace_and_type_spelling_rules() {
    let (compiler, _) = compiler();
    let compile = |decl: &str| {
        compiler.compile_source(
            &MAIN.replace("graph", &format!("{decl} graph")),
            &catalogs(),
        )
    };
    compile("type docs.Item2 = string").unwrap();
    for decl in [
        "type docs.item = string",
        "type docs.Bad_name = integer",
        "type docs.McpToolResult = string",
        "type inputs.Item = boolean",
        r#"prompt outputs.message = "hello""#,
    ] {
        let error = compile(decl).unwrap_err();
        let diagnostic = &error.diagnostics[0];
        assert_eq!(diagnostic.code, "C_NAME", "{decl}");
        assert!(matches!(
            diagnostic.location,
            DiagnosticLocation::SourceSpan(_)
        ));
    }
}

#[test]
fn authored_port_names_resolve_to_exact_native_types_and_text_is_an_alias() {
    let (compiler, _) = compiler();
    let compile = |ty: &str| {
        let source = format!(
            r#"ir_version="0.1" graph test.copy {{
            inputs={{a={ty}}} outputs={{b={ty}}} nodes{{}}
            edges{{edge copy{{from=inputs.a to=outputs.b}}}}
        }}"#
        );
        compiler.compile_source(&source, &catalogs()).unwrap()
    };
    for (name, kind) in [
        ("null", BuiltinType::Null),
        ("integer", BuiltinType::Integer),
        ("float", BuiltinType::Float),
        ("boolean", BuiltinType::Boolean),
        ("bytes", BuiltinType::Bytes),
        ("regex", BuiltinType::Regex),
        ("Error", BuiltinType::Error),
        ("json", BuiltinType::Json),
        ("text", BuiltinType::String),
        ("McpToolResult", BuiltinType::McpToolResult),
        ("McpResourceResult", BuiltinType::McpResourceResult),
        ("McpPromptResult", BuiltinType::McpPromptResult),
    ] {
        let compiled = compile(name);
        let fields = compiled.canonical_document.fields();
        let root = fields.scopes[&fields.root_scope].fields();
        let expected = Port::new(ValueType::builtin(kind), true);
        assert_eq!(root.inputs.get("a"), Some(&expected));
        assert_eq!(root.outputs.get("b"), Some(&expected));
    }
    assert_eq!(compile("text").fingerprint, compile("string").fingerprint);
}

#[test]
fn canonical_node_order_preserves_authored_descriptions_and_nested_expression_spans() {
    let (compiler, _) = compiler();
    let source = r#"ir_version="0.1" graph test.spans {
        inputs={} outputs={a=boolean,z=boolean}
        nodes {
            z=eval(boolean,not false){description="π" when=true}
            a=eval(boolean,1 == 2){description="first"}
        }
        edges {
            edge z{from=z.outputs.value to=outputs.z}
            edge a{from=a.outputs.value to=outputs.a}
        }
    }"#;
    let compiled = compiler.compile_source(source, &catalogs()).unwrap();
    let root = compiled.canonical_document.fields().root_scope;
    let path = |suffix: &str| format!("/scopes/{root}/nodes/{suffix}");
    let authored = |suffix: &str| {
        let canonical = path(suffix);
        let mut found = compiled
            .source_map
            .iter()
            .filter(|entry| entry.canonical_path == canonical);
        let span = &found.next().unwrap().span;
        assert!(found.next().is_none());
        &source[span.start_byte..span.end_byte]
    };
    assert_eq!(compiled.documentation[&path("0")], "first");
    assert_eq!(compiled.documentation[&path("1")], "π");
    assert!(authored("0").starts_with("a=eval"));
    assert!(authored("1").starts_with("z=eval"));
    assert_eq!(authored("0/operation/1"), "1 == 2");
    assert_eq!(authored("0/operation/1/1"), "1");
    assert_eq!(authored("0/operation/1/2"), "2");
    assert_eq!(authored("1/operation/1/1"), "false");
    assert_eq!(authored("1/guard"), "true");
}

#[test]
fn inline_provenance_is_bounded_during_lowering_before_final_reporting() {
    let (mut compiler, _) = compiler();
    let source = MAIN.replace("inputs", r#"description="π雪" inputs"#);
    let expected = compiler.compile_source(&source, &catalogs()).unwrap();
    assert!(expected.diagnostics.is_empty());
    assert!(!expected.source_map.is_empty());
    let mut bytes = 0;
    for entry in &expected.source_map {
        bytes += size_of::<SourceMapEntry>() + entry.canonical_path.len();
        bytes += entry.declaration_name.as_ref().map_or(0, String::len);
    }
    for (path, text) in &expected.documentation {
        bytes += path.len() + text.len();
    }
    compiler.config.frontend.max_report_bytes = bytes;
    let exact = compiler.compile_source(&source, &catalogs()).unwrap();
    assert_eq!(exact.documentation, expected.documentation);
    assert_eq!(exact.source_map, expected.source_map);
    compiler.config.frontend.max_report_bytes -= 1;
    let failure = compiler.compile_source(&source, &catalogs()).unwrap_err();
    assert_eq!(failure.diagnostics[0].code, "C_SOURCE_LIMIT");
    assert!(failure.diagnostics[0].message.contains("provenance"));
}
