use super::*;

#[test]
fn standard_bundle_requires_one_exact_manifest_per_category() {
    let (base, _) = compiler();
    let mut config = base.config().clone();
    let limits = &Limits::default();
    let mut records = Vec::new();
    let text = Port::new(ValueType::builtin(BuiltinType::String), true);
    let signature = FunctionSignature::new(vec![], vec![text.clone()], text, limits).unwrap();
    let aliases = "bytes compare content convert digest duration encoding errors execution \
        format json list logic map math net path presence regex schema set stats template \
        text time types uri validation version";
    for (i, alias) in aliases.split_whitespace().enumerate() {
        let suffix = match alias {
            "content" => "mcp-content",
            "validation" => "mcp-validation",
            "types" => "type",
            "errors" => "error",
            _ => alias,
        };
        let id = format!("htlk.{suffix}");
        let version = if alias == "content" {
            "2"
        } else {
            "1"
        };
        let digest = Digest::from_bytes([i as u8 + 1; 32]);
        let manifest = Library::new(
            id.clone(),
            version.into(),
            digest,
            vec![("inspect".parse().unwrap(), signature.clone())],
            limits,
        )
        .unwrap();
        config.libraries.insert(digest, manifest);
        records.push((alias, id, version, digest));
    }
    let compiler = Compiler::new(config.clone()).unwrap();
    let mut bytes = b"htlk.standard/1\n".to_vec();
    for (alias, id, version, digest) in records {
        for s in [alias, &id, version] {
            bytes.extend((s.len() as u64).to_be_bytes());
            bytes.extend(s.as_bytes());
        }
        bytes.extend(digest.as_bytes());
    }
    let pin = digest::hash_bytes(&bytes);
    assert_eq!(compiler.standard_bundle_digest(), Some(pin));
    check_standard_source(&compiler, pin);
    let extra = Digest::from_bytes([88; 32]);
    let manifest = Library::new(
        "htlk.list".into(),
        "1".into(),
        extra,
        vec![("inspect".parse().unwrap(), signature)],
        limits,
    )
    .unwrap();
    config.libraries.insert(extra, manifest);
    assert_eq!(
        Compiler::new(config).unwrap().standard_bundle_digest(),
        None
    );
}

fn check_standard_source(compiler: &Compiler, pin: Digest) {
    let source = format!(
        r#"ir_version="0.1"
        function_library std=functions.standard(){{version="1" digest="{pin}"}}
        prompt greeting="Hello {{name}}"
        graph test.standard{{inputs={{}} outputs={{result=string}}
        nodes{{step=eval(string,std.template.inspect(&greeting))}}
        edges{{edge value{{from=step.outputs.value to=outputs.result}}}}}}"#
    );
    let output = compiler.compile_source(&source, &catalogs()).unwrap();
    let fields = output.canonical_document.fields();
    assert_eq!(fields.libraries.len(), 1);
    assert_eq!(
        fields.libraries.values().next().unwrap().library_id(),
        "htlk.template"
    );
    for invalid in [
        source.replace("version=\"1\"", "version=\"2\""),
        source.replace(&pin.to_string(), &Digest::from_bytes([42; 32]).to_string()),
        source.replace("std.template", "std.missing"),
        source.replace("std.template", "std.list"),
        source.replace("&greeting", "&std"),
        source.replace("functions.standard", "predicates.standard"),
    ] {
        assert!(
            compiler.compile_source(&invalid, &catalogs()).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn selected_tool_embeds_exact_descriptor_and_only_reachable_schema_documents() {
    let (compiler, _) = compiler();
    let descriptor = r#"{"name":"lookup","inputSchema":{"$id":"https://example.org/request","type":"object","properties":{"q":{"$ref":"query"}}},"outputSchema":{"$id":"https://example.org/result","type":"object"}}"#;
    let tools = format!(r#"[{{"server":"service","descriptor":{descriptor}}}]"#);
    let schemas = r#"{"https://example.org/query":{"type":"string"},"https://example.org/unrelated":{"type":"integer"}}"#;
    let catalog = support::operation_catalogs(&tools, "[]", "[]", "[]", schemas);
    let source = r#"ir_version="0.1" graph test.tool{
        inputs={} outputs={result=json}
        nodes{args=eval(json,{}) work=call(mcp.tool("service","lookup")){
            retry{max_attempts=3 on=["MCP_TIMEOUT"] backoff_ms=[0,12]}
        }}
        edges{edge args{from=args.outputs.value to=work.inputs.arguments}
              edge result{from=work.outputs.value to=outputs.result}}}"#;
    let output = compiler.compile_source(source, &catalog).unwrap();
    let fields = output.canonical_document.fields();
    let work = &fields.scopes[&fields.root_scope].fields().nodes[1];
    let Operation::Mcp { retry, .. } = &work.fields().operation else {
        panic!()
    };
    let expected = RetryPolicy::new(
        3,
        vec!["MCP_TIMEOUT".into()],
        vec![0, 12],
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(retry, &expected);
    let doc = JsonDocument::new(descriptor.as_bytes(), &Limits::default()).unwrap();
    assert_eq!(fields.bindings.len(), 1);
    assert_eq!(
        fields.bindings.values().next().unwrap().descriptor(),
        doc.digest()
    );
    assert_eq!(fields.documents[&doc.digest()], doc);
    let urls = fields
        .schema_uris
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert_eq!(
        urls,
        [
            "https://example.org/query",
            "https://example.org/request",
            "https://example.org/result"
        ]
    );
    for digest in fields.schema_uris.values() {
        assert_eq!(fields.documents[digest].digest(), *digest);
    }
    assert_eq!(fields.documents.len(), 5);
}

#[test]
fn nested_task_retains_separate_callee_callback_and_render_dependencies() {
    let (base, _) = compiler();
    let mut config = base.config().clone();
    let limits = &Limits::default();
    let text = Port::new(ValueType::builtin(BuiltinType::String), true);
    let function = ValueType::new(
        ValueTypeKind::Function {
            parameters: vec![text.clone()],
            returns: Box::new(text.clone()),
        },
        TypeContext::Signature,
        limits,
    )
    .unwrap();
    let call = Digest::from_bytes([42; 32]);
    let callback = Digest::from_bytes([43; 32]);
    for (key, name, params) in [
        (call, "apply", vec![text.clone(), Port::new(function, true)]),
        (callback, "copy", vec![text.clone()]),
    ] {
        let sig = FunctionSignature::new(vec![], params, text.clone(), limits).unwrap();
        let library = Library::new(
            format!("test.{name}"),
            "1".into(),
            key,
            vec![(name.parse().unwrap(), sig)],
            limits,
        )
        .unwrap();
        config.libraries.insert(key, library);
    }
    let source = format!(
        r#"ir_version="0.1"
        predicate_library ops=predicates.library("test.apply"){{version="1" digest="{call}"}}
        predicate_library functions=predicates.library("test.copy"){{version="1" digest="{callback}"}}
        prompt selected="chosen"
        prompt unused="not included"
        task child{{inputs={{}} outputs={{value=string}}
            nodes{{work=eval(string,ops.apply(render(&selected,{{}}),&functions.copy))}}
            edges{{edge result{{from=work.outputs.value to=outputs.value}}}}}}
        graph test.dependencies{{inputs={{}} outputs={{value=string}} nodes{{item=use(child)}}
            edges{{edge result{{from=item.outputs.value to=outputs.value}}}}}}"#
    );
    let compiler = Compiler::new(config).unwrap();
    for changed in [
        source.replace("test.apply", "test.other"),
        source.replacen("version=\"1\"", "version=\"2\"", 1),
    ] {
        let error = compiler.compile_source(&changed, &catalogs()).unwrap_err();
        assert_eq!(error.diagnostics[0].code, "C_LIBRARY");
    }
    let output = compiler.compile_source(&source, &catalogs()).unwrap();
    let preferred = source
        .replace("predicate_library", "function_library")
        .replace("predicates.library", "functions.library");
    let compiled = compiler.compile_source(&preferred, &catalogs()).unwrap();
    assert_eq!(compiled.executable_bytes(), output.executable_bytes());
    let mixed = preferred.replacen("functions.library", "predicates.library", 1);
    assert!(compiler.compile_source(&mixed, &catalogs()).is_err());
    let fields = output.canonical_document.fields();
    assert_eq!(fields.scopes.len(), 2);
    assert_eq!(fields.libraries, compiler.config().libraries);
    assert_eq!(fields.templates.len(), 1);
    assert_eq!(
        fields.templates.values().next().unwrap().parts(),
        &[TemplatePart::Text("chosen".into())]
    );
}
