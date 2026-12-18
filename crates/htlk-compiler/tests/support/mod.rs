use super::*;

pub(super) fn operation_catalogs(
    tools: &str,
    resources: &str,
    templates: &str,
    prompts: &str,
    schemas: &str,
) -> MCPCatalogInputs {
    let header = format!(
        r#""catalog_version":"0.1","mcp_protocol_version":"2025-11-25","servers":{{"service":{{"deployment_id":"fixture","transport":"stdio","implementation_name":"fixture","implementation_version":"1"}}}},"schema_documents":{schemas}"#
    );
    let json = format!(
        r#"{{"tools":{{{header},"tools":{tools}}},"resources":{{{header},"resources":{resources},"templates":{templates}}},"prompts":{{{header},"prompts":{prompts}}}}}"#
    );
    MCPCatalogInputs::from_json(json.as_bytes(), &Limits::default()).unwrap()
}

pub(super) fn compiler() -> (Compiler, CanonicalDocument) {
    let l = Limits::default();
    let policy = PolicyDocument::new(
        PolicyFields {
            cost_unit: "credits".into(),
            defaults: ExecutionLimits::new()
                .with_timeout_ms(1000)
                .unwrap()
                .with_attempt_timeout_ms(100)
                .unwrap()
                .with_max_concurrency(1)
                .unwrap(),
            evaluator_limits: EvaluatorLimits {
                max_expression_depth: 64,
                max_value_bytes: 65536,
                max_collection_visits: 10000,
                max_regex_bytes: 4096,
                max_regex_compiled_bytes: 65536,
                max_output_bytes: 65536,
                max_steps: 100000,
            },
            maximum_scope_depth: 32,
            maximum_expanded_nodes: 1000,
        },
        &l,
    )
    .unwrap();
    let id = Digest::from_bytes([1; 32]);
    let e = EngineIdentity::new("fixture".into(), "1".into(), "1".into(), id, &l).unwrap();
    let profile = ExecutionProfile::new(id, e.clone(), e.clone(), e, policy.digest(), &l).unwrap();
    let scope = Scope::new(ScopeFields::default(), &l).unwrap();
    let mut fields = DocumentFields::new(
        "test.empty".into(),
        profile.clone(),
        scope.digest(&l).unwrap(),
    );
    fields.scopes.insert(fields.root_scope, scope);
    fields
        .documents
        .insert(policy.digest(), policy.document().clone());
    let document = CanonicalDocument::new(fields, &l).unwrap();
    (
        Compiler::new(CompilerConfig {
            profile,
            policy,
            libraries: BTreeMap::new(),
            default_mcp_retry: Default::default(),
            mcp_result_policies: BTreeMap::new(),
            mcp_result_documents: BTreeMap::new(),
            limits: l,
            frontend: FrontendLimits::default(),
            capabilities: CompilerCapabilities::default(),
            schema_options: NativeSchemaOptions::default(),
        })
        .unwrap(),
        document,
    )
}

pub(super) fn catalogs() -> MCPCatalogInputs {
    MCPCatalogInputs::from_json(br#"{
      "tools":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25","servers":{},"schema_documents":{},"tools":[]},
      "resources":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25","servers":{},"schema_documents":{},"resources":[],"templates":[]},
      "prompts":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25","servers":{},"schema_documents":{},"prompts":[]}
    }"#, &Limits::default()).unwrap()
}

pub(super) fn bundle_with_sources(sources: &[(&str, &str)]) -> SourceBundle {
    let package = SourcePackage {
        manifest: SourcePackageManifest {
            package_name: "test.package".into(),
            package_version: "0.1".into(),
            modules: sources
                .iter()
                .map(|(m, _)| (m.to_string(), format!("src/{m}.htlk")))
                .collect(),
            dependencies: BTreeMap::new(),
        },
        sources: sources
            .iter()
            .map(|(m, s)| (format!("src/{m}.htlk"), s.to_string()))
            .collect(),
    };
    let id = package.digest(&Limits::default()).unwrap();
    SourceBundle {
        entry: ModuleRef {
            package_digest: id,
            module_path: "main".into(),
        },
        packages: BTreeMap::from([(id, package)]),
    }
}
