use super::*;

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
