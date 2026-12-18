//! Trusted configuration and snapshot checks before semantic analysis.
use super::*;
pub(super) fn config(config: &CompilerConfig) -> Result<()> {
    config
        .limits
        .validate()
        .map_err(crate::diagnostic::policy)?;
    PolicyDocument::decode(config.policy.document().as_bytes(), &config.limits)
        .map_err(crate::diagnostic::policy)?;
    config
        .profile
        .to_value(&config.limits)
        .map_err(crate::diagnostic::policy)?;
    if config.profile.policy_document() != config.policy.digest() {
        return Err(fail(
            "C_POLICY",
            "profile does not select configured policy",
        ));
    }
    check_capabilities(&config.policy.fields().defaults, config.capabilities)?;
    config
        .default_mcp_retry
        .to_value(&config.limits)
        .map_err(crate::diagnostic::policy)?;
    limits(config)?;
    libraries(config)?;
    result_policies(config)
}
fn limits(config: &CompilerConfig) -> Result<()> {
    let f = &config.frontend;
    if [
        f.max_source_bytes,
        f.max_packages,
        f.max_modules,
        f.max_depth,
        f.max_tokens,
        f.max_report_bytes,
        f.max_work,
        f.max_intermediate_bytes,
        config.schema_options.max_pattern_bytes,
        config.schema_options.max_regex_compiled_bytes,
    ]
    .contains(&0)
        || f.max_depth > 128
    {
        return Err(fail("C_POLICY", "invalid frontend/schema limits"));
    }
    Ok(())
}
fn libraries(config: &CompilerConfig) -> Result<()> {
    for (id, library) in &config.libraries {
        if id != &library.implementation_digest() {
            return Err(fail("C_LIBRARY", "incorrect linked manifest key"));
        }
        library
            .to_value(&config.limits)
            .map_err(crate::diagnostic::library)?;
        for (_, signature) in library.functions() {
            crate::analyzer::check_function_signature(signature, &config.limits)
                .map_err(crate::diagnostic::library)?;
        }
    }
    Ok(())
}
fn result_policies(config: &CompilerConfig) -> Result<()> {
    for policy in config.mcp_result_policies.values() {
        policy
            .to_value(&config.limits)
            .map_err(crate::diagnostic::policy)?;
    }
    let mut document_bytes = 0usize;
    for (id, document) in &config.mcp_result_documents {
        if id != &document.digest() {
            return Err(fail("C_SCHEMA", "incorrect result document identity"));
        }
        JsonDocument::decode(document.as_bytes(), &config.limits)
            .map_err(crate::diagnostic::schema)?;
        document_bytes = document_bytes
            .checked_add(document.as_bytes().len())
            .ok_or_else(|| fail("C_SOURCE_LIMIT", "result document allowance"))?;
        if document_bytes > config.frontend.max_intermediate_bytes {
            return Err(fail("C_SOURCE_LIMIT", "result document allowance"));
        }
    }
    Ok(())
}
impl Compiler {
    pub(super) fn admit(&self, f: &DocumentFields, catalogs: &MCPCatalogInputs) -> Result<()> {
        self.profile(f)?;
        self.bindings(f, catalogs)?;
        for scope in f.scopes.values() {
            check_capabilities(&scope.fields().limits, self.config.capabilities)?;
            for node in &scope.fields().nodes {
                check_capabilities(&node.fields().limits, self.config.capabilities)?;
            }
        }
        schemas(f, catalogs, &self.config.limits)
    }
    fn profile(&self, f: &DocumentFields) -> Result<()> {
        if f.profile != self.config.profile
            || f.documents.get(&self.config.policy.digest()) != Some(self.config.policy.document())
        {
            return Err(fail(
                "C_POLICY",
                "document does not match fixed compiler profile/policy",
            ));
        }
        for (id, library) in &f.libraries {
            if self.config.libraries.get(id) != Some(library) {
                return Err(fail(
                    "C_LIBRARY",
                    "document manifest is not the complete linked library",
                ));
            }
        }
        Ok(())
    }
    fn bindings(&self, f: &DocumentFields, catalogs: &MCPCatalogInputs) -> Result<()> {
        let l = &self.config.limits;
        for binding in f.bindings.values() {
            let descriptor = catalogs.descriptor(binding, l)?;
            if f.documents.get(&binding.descriptor()) != Some(descriptor) {
                return Err(fail(
                    "C_MCP",
                    "selected descriptor bytes differ from supplied catalogs",
                ));
            }
            if let Some(policy) = binding.result_policy()
                && policy != &self.tool_result_policy(binding.server(), binding.descriptor())?
            {
                return Err(fail(
                    "C_POLICY",
                    "tool result policy differs from trusted host selection",
                ));
            }
        }
        Ok(())
    }
}
fn embedded_roots(f: &DocumentFields, l: &Limits) -> Result<BTreeMap<String, Digest>> {
    let mut embedded = BTreeMap::new();
    for binding in f.bindings.values() {
        for id in binding.schema_roots() {
            let document = f
                .documents
                .get(&id)
                .ok_or_else(|| fail("C_SCHEMA", "missing embedded schema"))?;
            let base = crate::analyzer::embedded_schema_base(document, l)
                .map_err(crate::diagnostic::schema)?;
            if embedded.insert(base, id).is_some_and(|old| old != id) {
                return Err(fail(
                    "C_SCHEMA",
                    "conflicting embedded schema retrieval root",
                ));
            }
        }
    }
    Ok(embedded)
}
fn schemas(f: &DocumentFields, catalogs: &MCPCatalogInputs, l: &Limits) -> Result<()> {
    let embedded = embedded_roots(f, l)?;
    for (uri, id) in &f.schema_uris {
        // Equal document bytes do not make a different retrieval URI embedded.
        let is_embedded = embedded.get(uri) == Some(id);
        if (!is_embedded || catalogs.schemas.contains_key(uri))
            && catalogs.schemas.get(uri) != f.documents.get(id)
        {
            return Err(fail(
                "C_SCHEMA",
                "external schema snapshot differs from supplied catalogs",
            ));
        }
    }
    Ok(())
}
fn check_capabilities(limits: &ExecutionLimits, capabilities: CompilerCapabilities) -> Result<()> {
    if (limits.max_tokens().is_some() && !capabilities.hard_token_limit)
        || (limits.max_cost_units().is_some() && !capabilities.hard_cost_limit)
    {
        return Err(fail(
            "C_POLICY",
            "host does not support the requested hard token/cost budget",
        ));
    }
    Ok(())
}
