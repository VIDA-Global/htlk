use super::*;
mod bundles;

#[test]
fn trusted_result_documents_require_exact_identity_and_one_cumulative_allowance() {
    let (compiler, _) = compiler();
    let mut config = compiler.config().clone();
    let first = JsonDocument::new(br#"{"type":"integer"}"#, &config.limits).unwrap();
    let second = JsonDocument::new(br#"{"type":"string"}"#, &config.limits).unwrap();
    let total = first.as_bytes().len() + second.as_bytes().len();
    config
        .mcp_result_documents
        .insert(first.digest(), second.clone());
    let error = |config| {
        Compiler::new(config)
            .err()
            .unwrap()
            .diagnostics
            .remove(0)
            .code
    };
    assert_eq!(error(config.clone()), "C_SCHEMA");
    config.mcp_result_documents.insert(first.digest(), first);
    config.mcp_result_documents.insert(second.digest(), second);
    config.frontend.max_depth = 128;
    config.frontend.max_intermediate_bytes = total;
    Compiler::new(config.clone()).unwrap();
    config.frontend.max_intermediate_bytes = total - 1;
    assert_eq!(error(config.clone()), "C_SOURCE_LIMIT");
    config.frontend.max_intermediate_bytes = total + 1;
    config.frontend.max_depth = 129;
    assert_eq!(error(config.clone()), "C_POLICY");
    config.frontend.max_depth = 127;
    Compiler::new(config).unwrap();
}

#[test]
fn a_compiled_bundle_cannot_supply_its_own_catalog_authority_on_readmission() {
    let (compiler, _) = compiler();
    let source = r#"ir_version="0.1" graph test.lookup {
        inputs={} outputs={value=McpToolResult}
        nodes{args=eval(json,{}) work=call(mcp.tool("service","lookup"))}
        edges{edge args{from=args.outputs.value to=work.inputs.arguments}
              edge result{from=work.outputs.value to=outputs.value}}
    }"#;
    let bundle = bundle_with_sources(&[("main", source)]);
    let catalogs = support::operation_catalogs(
        r#"[{"server":"service","descriptor":{"name":"lookup","inputSchema":{"type":"object"}}}]"#,
        "[]",
        "[]",
        "[]",
        "{}",
    );
    let artifact = compiler.compile_bundle(&bundle, &catalogs).unwrap();
    let document = artifact.canonical_document();
    let readmitted = compiler
        .compile_document(document.clone(), &catalogs)
        .unwrap();
    assert_eq!(artifact.fingerprint(), readmitted.fingerprint());
    let rejected = compiler
        .compile_document(document.clone(), &support::catalogs())
        .unwrap_err();
    assert_eq!(rejected.diagnostics[0].code, "C_MCP");
}
