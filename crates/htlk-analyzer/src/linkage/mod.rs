//! Semantic document closure, interfaces and offline schema linkage.
mod binding;

use crate::{
    LinkageError as Error, NativeSchemaOptions, NativeSchemas, SchemaCatalog, StructuralSummary,
};
use htlk_executable::{
    cbor::{LimitKind, Limits},
    digest::Digest,
    *,
};
use std::collections::{BTreeMap, BTreeSet};

/// Focused offline document checks. Whole-document verification additionally
/// binds graph and expression plans to an immutable document through analyze_document.
pub trait DocumentAnalysis {
    /// Builds the exact reachable offline schema catalog.
    ///
    /// # Errors
    /// Returns missing/mismatched schema roots, closure or resource failures.
    fn schema_catalog(&self, limits: &Limits) -> Result<SchemaCatalog, Error>;

    /// Prepares native offline schemas and checks callable object roots.
    ///
    /// # Errors
    /// Returns catalog, native schema or resource failures.
    fn native_schemas(
        &self,
        options: NativeSchemaOptions,
        limits: &Limits,
    ) -> Result<NativeSchemas, Error>;

    /// Checks pinned MCP descriptor schemas and compound-selection consistency.
    ///
    /// # Errors
    /// Returns missing descriptors, protocol failures, conflicts or limits.
    fn validate_mcp_descriptors(&self, limits: &Limits) -> Result<(), Error>;
}

impl DocumentAnalysis for CanonicalDocument {
    fn schema_catalog(&self, limits: &Limits) -> Result<SchemaCatalog, Error> {
        self.to_value(limits)?;
        linked_catalog(self, limits)
    }

    fn native_schemas(
        &self,
        options: NativeSchemaOptions,
        limits: &Limits,
    ) -> Result<NativeSchemas, Error> {
        self.to_value(limits)?;
        linked_schemas(self, options, limits)
    }

    fn validate_mcp_descriptors(&self, limits: &Limits) -> Result<(), Error> {
        self.to_value(limits)?;
        validate_mcp(self, limits, &mut None, &mut Vec::new())
    }
}

// Public standalone checks validate bounds above. Whole-document analysis
// has already done so in verify_located on this exact immutable document.
fn linked_catalog(document: &CanonicalDocument, limits: &Limits) -> Result<SchemaCatalog, Error> {
    let f = document.fields();

    let roots = embedded_roots(f, limits)?;
    bound_catalog(f, limits)?;
    let catalog = build_catalog(f, limits)?;
    let mut root_uris = Vec::new();
    root_uris
        .try_reserve_exact(roots.len())
        .map_err(allocation)?;
    root_uris.extend(roots.values().map(String::as_str));
    let closure = catalog.reference_closure(&root_uris, limits)?;
    if closure.retrieval_uris().len() != f.schema_uris.len() {
        return Err(Error::UnreachableRecord("schema URI"));
    }
    check_document_use(f)?;
    Ok(catalog)
}

pub(crate) fn linked_schemas(
    document: &CanonicalDocument,
    options: NativeSchemaOptions,
    limits: &Limits,
) -> Result<NativeSchemas, Error> {
    let catalog = linked_catalog(document, limits)?;
    let schemas = NativeSchemas::compile_diagnostic(&catalog, options, limits)
        .map_err(|e| Error::SchemaDiagnostic(Box::new(e)))?;
    for binding in document.fields().bindings.values() {
        if let McpBindingKind::Tool {
            input_schema,
            output_schema,
            ..
        } = binding.kind()
        {
            for id in [Some(*input_schema), *output_schema].into_iter().flatten() {
                let document = document
                    .fields()
                    .documents
                    .get(&id)
                    .ok_or(Error::MissingRecord("tool schema document"))?;
                schemas
                    .require_object_root(&crate::embedded_schema_base(document, limits)?)
                    .map_err(|error| {
                        Error::SchemaDiagnostic(Box::new(crate::NativeSchemaDiagnostic {
                            location: Some(crate::SchemaDiagnosticLocation {
                                document: document.digest(),
                                pointer: JsonPointer::new("", limits).expect("empty pointer"),
                            }),
                            error,
                        }))
                    })?;
            }
        }
    }
    Ok(schemas)
}

fn embedded_roots(f: &DocumentFields, limits: &Limits) -> Result<BTreeMap<Digest, String>, Error> {
    let mut roots = BTreeMap::new();
    for binding in f.bindings.values() {
        for id in binding.schema_roots() {
            if let std::collections::btree_map::Entry::Vacant(entry) = roots.entry(id) {
                let document = f
                    .documents
                    .get(&id)
                    .ok_or(Error::MissingRecord("tool schema document"))?;
                let base = crate::embedded_schema_base(document, limits)?;
                if f.schema_uris.get(&base) != Some(&id) {
                    return Err(Error::SchemaRootMismatch);
                }
                entry.insert(base);
            }
        }
    }
    Ok(roots)
}

fn bound_catalog(f: &DocumentFields, limits: &Limits) -> Result<(), Error> {
    let mut bytes = 0usize;
    for (uri, id) in &f.schema_uris {
        let document = f
            .documents
            .get(id)
            .ok_or(Error::MissingRecord("schema URI document"))?;
        for n in [uri.len(), document.as_bytes().len()] {
            bytes = bytes.checked_add(n).ok_or(Error::LimitExceeded {
                limit: LimitKind::DocumentBytes,
                maximum: limits.max_document_bytes,
            })?;
            check(bytes, limits.max_document_bytes, LimitKind::DocumentBytes)?;
        }
    }
    Ok(())
}

fn build_catalog(f: &DocumentFields, limits: &Limits) -> Result<SchemaCatalog, Error> {
    let mut documents = Vec::new();
    for (uri, id) in &f.schema_uris {
        let snapshot = JsonDocument::decode(f.documents[id].as_bytes(), limits)?;
        documents.try_reserve(1).map_err(allocation)?;
        documents.push((owned(uri)?, snapshot));
    }
    SchemaCatalog::new(documents, limits).map_err(Into::into)
}

fn check_document_use(f: &DocumentFields) -> Result<(), Error> {
    let mut used_documents: BTreeSet<_> = f.schema_uris.values().copied().collect();
    used_documents.insert(f.profile.policy_document());
    used_documents.extend(f.bindings.values().map(McpBinding::descriptor));
    used_documents.extend(
        f.bindings
            .values()
            .filter_map(McpBinding::inference_evidence),
    );
    if f.documents.keys().any(|id| !used_documents.contains(id)) {
        return Err(Error::UnreachableRecord("JSON document"));
    }
    Ok(())
}

fn selection(binding: &McpBinding) -> (crate::McpDescriptorKind, &'static str, &str) {
    use crate::McpDescriptorKind as K;
    match binding.kind() {
        McpBindingKind::Tool { name, .. } => (K::Tool, "tool", name),
        McpBindingKind::Resource { uri } => (K::Resource, "resource", uri),
        McpBindingKind::Template { uri_template } => {
            (K::ResourceTemplate, "template", uri_template)
        },
        McpBindingKind::Prompt { name } => (K::Prompt, "prompt", name),
    }
}

fn validate_descriptor(
    document: &CanonicalDocument,
    binding: &McpBinding,
    kind: crate::McpDescriptorKind,
    limits: &Limits,
) -> Result<(), Error> {
    let descriptor = document
        .fields()
        .documents
        .get(&binding.descriptor())
        .ok_or(Error::MissingRecord("descriptor document"))?;
    crate::validate_mcp_descriptor(kind, descriptor, limits)?;
    Ok(())
}

fn validate_mcp(
    document: &CanonicalDocument,
    limits: &Limits,
    path: &mut Option<String>,
    related: &mut Vec<String>,
) -> Result<(), Error> {
    let mut selections = BTreeMap::new();
    let mut checked = BTreeSet::new();
    let mut inferred = BTreeMap::new();
    for (id, binding) in &document.fields().bindings {
        *path = Some(format!("/bindings/{id}"));
        related.clear();
        related.push(format!("/documents/{}", binding.descriptor()));

        let (kind, tag, selected) = selection(binding);
        if checked.insert((tag, binding.descriptor())) {
            validate_descriptor(document, binding, kind, limits)?;
        }
        let key = (binding.server().digest(limits)?, tag, selected);
        if let Some((previous, previous_binding)) =
            selections.insert(key, (binding.descriptor(), *id))
            && previous != binding.descriptor()
        {
            related.push(format!("/bindings/{previous_binding}"));
            return Err(Error::ConflictingMcpSelection);
        }
        if let Some(evidence) = binding.inference_evidence() {
            related.push(format!("/documents/{evidence}"));
        }
        binding::inference(binding, document.fields(), limits, &mut inferred)?;
    }
    Ok(())
}

pub(crate) fn mcp_located(
    document: &CanonicalDocument,
    limits: &Limits,
) -> Result<(), crate::DocumentAnalysisError> {
    let mut path = None;
    let mut related = Vec::new();

    validate_mcp(document, limits, &mut path, &mut related)
        .map_err(|error| located(error, path, related, limits))
}

fn located(
    error: Error,
    path: Option<String>,
    related: Vec<String>,
    limits: &Limits,
) -> crate::DocumentAnalysisError {
    if let Some(path) = path
        && let Ok(location) = crate::diagnostic::location(&path, None, limits)
    {
        return crate::DocumentAnalysisError::LocatedLinkage(Box::new(crate::LinkageDiagnostic {
            location,
            related_locations: related
                .iter()
                .filter_map(|p| crate::diagnostic::location(p, None, limits).ok())
                .collect(),
            error,
        }));
    }
    error.into()
}

pub(crate) fn verify(
    document: &CanonicalDocument,
    l: &Limits,
) -> Result<(PolicyDocument, StructuralSummary), Error> {
    let mut path = None;
    let mut related = Vec::new();
    verify_inner(document, l, &mut path, &mut related)
}

pub(crate) fn verify_located(
    document: &CanonicalDocument,
    l: &Limits,
) -> Result<(PolicyDocument, StructuralSummary), crate::DocumentAnalysisError> {
    let mut path = None;
    let mut related = Vec::new();

    verify_inner(document, l, &mut path, &mut related)
        .map_err(|error| located(error, path, related, l))
}

fn verify_inner(
    document: &CanonicalDocument,
    l: &Limits,
    path: &mut Option<String>,
    related: &mut Vec<String>,
) -> Result<(PolicyDocument, StructuralSummary), Error> {
    document.to_value(l)?;
    let f = document.fields();

    validate_roles(f, path)?;
    let policy = validate_metadata(f, l, path)?;
    let mut links = Links::new(f, l, path, related)?;
    links.scopes()?;
    links.exact()?;
    links.descriptors(l)?;
    links.signatures()?;
    *path = Some(format!("/documents/{}", f.profile.policy_document()));
    related.clear();
    let summary = crate::structure::analyze(f, policy.fields())?;
    Ok((policy, summary))
}

fn validate_roles(f: &DocumentFields, path: &mut Option<String>) -> Result<(), Error> {
    *path = Some("/root_scope".into());
    let roles = scope_roles(f, path)?;
    for (id, scope) in &f.scopes {
        *path = Some(format!("/scopes/{id}"));
        if roles[id] & 1 != 0 {
            crate::context::scope_at(
                scope,
                ScopeContext::Ordinary,
                &format!("/scopes/{id}"),
                path,
            )?;
        }
        if roles[id] & 2 != 0 {
            crate::context::scope_at(
                scope,
                ScopeContext::LoopBody,
                &format!("/scopes/{id}"),
                path,
            )?;
        }
    }
    Ok(())
}

fn validate_metadata(
    f: &DocumentFields,
    l: &Limits,
    path: &mut Option<String>,
) -> Result<PolicyDocument, Error> {
    *path = Some("/profile/policy_document".into());
    let policy = f
        .documents
        .get(&f.profile.policy_document())
        .ok_or(Error::MissingRecord("policy document"))?;
    let policy = PolicyDocument::decode(policy.as_bytes(), l)?;
    for (uri, id) in &f.schema_uris {
        *path = Some(format!("/schema_uris/{}", crate::diagnostic::escape(uri)));
        if !f.documents.contains_key(id) {
            return Err(Error::MissingRecord("schema URI document"));
        }
    }
    for (id, template) in &f.templates {
        *path = Some(format!("/templates/{id}"));
        crate::context::template(template)?;
    }
    Ok(policy)
}

struct Links<'a, 'p> {
    fields: &'a DocumentFields,
    path: &'p mut Option<String>,
    related: &'p mut Vec<String>,
    schema_roots: BTreeSet<Digest>,
    template_variables: BTreeMap<Digest, BTreeSet<&'a str>>,
    used: Used,
}

impl<'a, 'p> Links<'a, 'p> {
    fn new(
        f: &'a DocumentFields,
        l: &Limits,
        path: &'p mut Option<String>,
        related: &'p mut Vec<String>,
    ) -> Result<Self, Error> {
        let mut schema_roots = BTreeSet::new();
        let mut template_variables = BTreeMap::new();
        for (id, binding) in &f.bindings {
            *path = Some(format!("/bindings/{id}"));
            if let McpBindingKind::Template { uri_template } = binding.kind() {
                template_variables.insert(*id, uri_template_variables(uri_template, l)?);
            }
            schema_roots.extend(binding.schema_roots());
        }
        Ok(Self {
            fields: f,
            path,
            related,
            schema_roots,
            template_variables,
            used: Used::default(),
        })
    }

    fn scopes(&mut self) -> Result<(), Error> {
        let f = self.fields;
        for (scope_id, scope) in &f.scopes {
            let base = format!("/scopes/{scope_id}");
            *self.path = Some(base.clone());
            self.related.clear();
            let s = scope.fields();

            self.scope_interface(s, &base)?;
            for (index, node) in s.nodes.iter().enumerate() {
                self.node(node.fields(), &format!("{base}/nodes/{index}"))?;
            }
        }
        Ok(())
    }

    fn scope_interface(&mut self, s: &ScopeFields, base: &str) -> Result<(), Error> {
        let f = self.fields;
        let path = &mut *self.path;
        for (name, table) in [
            ("inputs", &s.inputs),
            ("outputs", &s.outputs),
            ("carried", &s.carried),
        ] {
            type_documents(
                table,
                f,
                &self.schema_roots,
                &format!("{base}/{name}"),
                path,
            )?;
        }
        expression(
            &s.preconditions,
            f,
            &mut self.used,
            &format!("{base}/preconditions"),
            path,
        )?;
        expression(
            &s.postconditions,
            f,
            &mut self.used,
            &format!("{base}/postconditions"),
            path,
        )?;
        for (index, edge) in s.edges.iter().enumerate() {
            expression(
                edge.guard(),
                f,
                &mut self.used,
                &format!("{base}/edges/{index}/guard"),
                path,
            )?;
        }
        Ok(())
    }

    fn node(&mut self, n: &NodeFields, node_path: &str) -> Result<(), Error> {
        let f = self.fields;
        let path = &mut *self.path;
        let related = &mut *self.related;
        *path = Some(node_path.to_owned());
        related.clear();
        type_documents(
            &n.inputs,
            f,
            &self.schema_roots,
            &format!("{node_path}/inputs"),
            path,
        )?;
        type_documents(
            &n.outputs,
            f,
            &self.schema_roots,
            &format!("{node_path}/outputs"),
            path,
        )?;
        for (field, e) in [
            ("guard", &n.guard),
            ("preconditions", &n.preconditions),
            ("postconditions", &n.postconditions),
        ] {
            expression(e, f, &mut self.used, &format!("{node_path}/{field}"), path)?;
        }
        *path = Some(format!("{node_path}/operation"));
        related.clear();
        match &n.operation {
            Operation::Eval(e) => expression(
                e,
                f,
                &mut self.used,
                &format!("{node_path}/operation/1"),
                path,
            ),
            Operation::Mcp { binding, .. } => self.mcp(n, binding),
            Operation::Scope(d) | Operation::Loop { body: d, .. } => self.nested(n, d, node_path),
            // These runtime observations have no expression or catalog dependencies.
            Operation::Wait { .. } | Operation::Inspect(_) => Ok(()),
        }
    }

    fn mcp(&mut self, n: &NodeFields, binding: &Digest) -> Result<(), Error> {
        let f = self.fields;
        let b = f
            .bindings
            .get(binding)
            .ok_or(Error::MissingRecord("binding"))?;
        self.used.bindings.insert(*binding);
        self.related.push(format!("/bindings/{binding}"));
        binding::ports(n, b, f)?;
        if let Some(variables) = self.template_variables.get(binding) {
            binding::template_ports(n, variables)?;
        }
        Ok(())
    }

    fn nested(&mut self, n: &NodeFields, d: &Digest, node_path: &str) -> Result<(), Error> {
        let f = self.fields;
        let target = f
            .scopes
            .get(d)
            .ok_or(Error::MissingRecord("scope"))?
            .fields();
        self.related.push(format!("/scopes/{d}"));
        if n.inputs != target.inputs || n.outputs != target.outputs {
            return Err(Error::ScopeInterfaceMismatch);
        }
        if let Operation::Loop { initializers, until, .. } = &n.operation {
            check_initializers(initializers, n, target)?;
            expression(
                until,
                f,
                &mut self.used,
                &format!("{node_path}/operation/3"),
                self.path,
            )?;
        }
        Ok(())
    }

    fn exact(&mut self) -> Result<(), Error> {
        let f = self.fields;
        let used = &self.used;
        *self.path = None;
        self.related.clear();
        exact(&used.bindings, f.bindings.keys(), "binding")?;
        exact(&used.templates, f.templates.keys(), "template")?;
        exact(&used.libraries, f.libraries.keys(), "library")?;
        Ok(())
    }

    fn descriptors(&mut self, l: &Limits) -> Result<(), Error> {
        let f = self.fields;
        for (id, binding) in &f.bindings {
            *self.path = Some(format!("/bindings/{id}"));
            self.related.clear();
            if f.documents.contains_key(&binding.descriptor()) {
                self.related
                    .push(format!("/documents/{}", binding.descriptor()));
            }
            binding::descriptor(binding, f, l)?;
        }
        Ok(())
    }

    fn signatures(&mut self) -> Result<(), Error> {
        let f = self.fields;
        for (id, lib) in &f.libraries {
            for (name, sig) in lib.functions() {
                *self.path = Some(format!("/libraries/{id}/functions/{name}"));
                self.related.clear();
                crate::context::signature(sig)?;
                for port in sig
                    .parameters()
                    .iter()
                    .chain(std::iter::once(sig.returns()))
                {
                    type_refs(port.value_type(), f, &self.schema_roots)?;
                }
            }
        }
        Ok(())
    }
}

fn check_initializers(
    initializers: &[(Identifier, Identifier)],
    n: &NodeFields,
    target: &ScopeFields,
) -> Result<(), Error> {
    if initializers.len() != target.carried.len() {
        return Err(Error::ScopeInterfaceMismatch);
    }
    for (carried, input) in initializers {
        let source = n
            .inputs
            .get(input.as_str())
            .ok_or(Error::ScopeInterfaceMismatch)?;
        if target.carried.get(carried.as_str()) != Some(source) {
            return Err(Error::ScopeInterfaceMismatch);
        }
    }
    Ok(())
}

fn scope_roles(
    f: &DocumentFields,
    path: &mut Option<String>,
) -> Result<BTreeMap<Digest, u8>, Error> {
    let mut roles = BTreeMap::new();
    let mut adjacency = BTreeMap::new();
    let mut work = vec![(f.root_scope, 1, "/root_scope".to_owned())];
    while let Some((id, role, origin)) = work.pop() {
        *path = Some(origin);
        let scope = f.scopes.get(&id).ok_or(Error::MissingRecord("scope"))?;
        let known = roles.entry(id).or_insert(0);
        if *known & role != 0 {
            continue;
        }
        *known |= role;
        if let std::collections::btree_map::Entry::Vacant(entry) = adjacency.entry(id) {
            let children = scope_children(scope, id);
            work.extend(children.iter().cloned());
            entry.insert(
                children
                    .into_iter()
                    .map(|(id, role, _)| (id, role))
                    .collect::<Vec<_>>(),
            );
        }
    }
    if roles.len() != f.scopes.len() {
        return Err(Error::UnreachableRecord("scope"));
    }

    check_cycles(f, &adjacency)?;
    Ok(roles)
}

fn scope_children(scope: &Scope, id: Digest) -> Vec<(Digest, u8, String)> {
    scope
        .fields()
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(index, n)| match &n.fields().operation {
            Operation::Scope(d) => Some((*d, 1, format!("/scopes/{id}/nodes/{index}/operation/1"))),
            Operation::Loop { body, .. } => {
                Some((*body, 2, format!("/scopes/{id}/nodes/{index}/operation/1")))
            },
            _ => None,
        })
        .collect()
}

fn check_cycles(
    f: &DocumentFields,
    adjacency: &BTreeMap<Digest, Vec<(Digest, u8)>>,
) -> Result<(), Error> {
    let mut degree: BTreeMap<_, usize> = f.scopes.keys().map(|d| (*d, 0)).collect();
    for children in adjacency.values() {
        for (d, _) in children {
            *degree.get_mut(d).ok_or(Error::MissingRecord("scope"))? += 1;
        }
    }
    let mut ready: Vec<_> = degree
        .iter()
        .filter_map(|(d, n)| (*n == 0).then_some(*d))
        .collect();
    let mut count = 0;
    while let Some(d) = ready.pop() {
        count += 1;
        for (child, _) in &adjacency[&d] {
            let n = degree.get_mut(child).expect("key checked");
            *n -= 1;
            if *n == 0 {
                ready.push(*child);
            }
        }
    }
    if count != f.scopes.len() {
        return Err(Error::ScopeCycle);
    }
    Ok(())
}

#[derive(Default)]
struct Used {
    bindings: BTreeSet<Digest>,
    templates: BTreeSet<Digest>,
    libraries: BTreeSet<Digest>,
}

fn exact<'a>(
    used: &BTreeSet<Digest>,
    mut keys: impl Iterator<Item = &'a Digest>,
    kind: &'static str,
) -> Result<(), Error> {
    if keys.any(|d| !used.contains(d)) {
        Err(Error::UnreachableRecord(kind))
    } else {
        Ok(())
    }
}

fn expression(
    e: &Expression,
    f: &DocumentFields,
    used: &mut Used,
    base: &str,
    path: &mut Option<String>,
) -> Result<(), Error> {
    *path = Some(base.to_owned());
    use ExpressionKind as E;
    match e.kind() {
        E::Call {
            function: FunctionId::Library { library, name },
            arguments,
        } => function(f, used, library, name, Some(arguments.len()))?,
        E::FunctionRef { library, name } => function(f, used, library, name, None)?,
        E::Render { template, arguments } => render(f, used, template, arguments)?,
        _ => (),
    }
    for (index, child) in e.children().enumerate() {
        expression(
            child,
            f,
            used,
            &crate::diagnostic::child_path(e, base, index).expect("direct expression child"),
            path,
        )?;
    }
    Ok(())
}

fn render(
    f: &DocumentFields,
    used: &mut Used,
    template: &Digest,
    arguments: &[(Identifier, Expression)],
) -> Result<(), Error> {
    let t = f
        .templates
        .get(template)
        .ok_or(Error::MissingRecord("template"))?;
    if t.parameters().len() != arguments.len()
        || t.parameters()
            .iter()
            .zip(arguments)
            .any(|((p, _), (a, _))| p != a)
    {
        return Err(Error::TemplateArguments);
    }
    used.templates.insert(*template);
    Ok(())
}

fn function(
    f: &DocumentFields,
    used: &mut Used,
    library: &Digest,
    name: &Identifier,
    arity: Option<usize>,
) -> Result<(), Error> {
    let lib = f
        .libraries
        .get(library)
        .ok_or(Error::MissingRecord("library"))?;
    let sig = lib
        .function(name.as_str())
        .ok_or(Error::MissingRecord("function"))?;
    if arity.is_some_and(|n| sig.parameters().len() != n) {
        return Err(Error::FunctionArity);
    }
    used.libraries.insert(*library);
    Ok(())
}

fn type_documents(
    table: &PortTable,
    f: &DocumentFields,
    roots: &BTreeSet<Digest>,
    base: &str,
    path: &mut Option<String>,
) -> Result<(), Error> {
    for (name, p) in table.iter() {
        *path = Some(format!("{base}/{name}/type"));
        type_refs(p.value_type(), f, roots)?;
    }
    Ok(())
}

fn type_refs(t: &ValueType, f: &DocumentFields, roots: &BTreeSet<Digest>) -> Result<(), Error> {
    crate::context::visit_type(t, &|kind| {
        if let ValueTypeKind::Schema(d) = kind {
            if !f.documents.contains_key(d) {
                return Err(Error::MissingRecord("type schema document"));
            }
            if !roots.contains(d) {
                return Err(Error::UnreachedSchemaType);
            }
        }
        Ok(())
    })
}

fn allocation(_: std::collections::TryReserveError) -> Error {
    Error::AllocationFailed
}

fn owned(s: &str) -> Result<String, Error> {
    let mut v = String::new();
    v.try_reserve_exact(s.len()).map_err(allocation)?;
    v.push_str(s);
    Ok(v)
}

fn check(n: usize, maximum: usize, limit: LimitKind) -> Result<(), Error> {
    if n > maximum {
        Err(Error::LimitExceeded { limit, maximum })
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbolic_scope_dependencies_reject_cycles_without_recursion() {
        let limits = Limits::default();
        let id = Digest::from_bytes([7; 32]);
        let engine =
            EngineIdentity::new("engine".into(), "1".into(), "1".into(), id, &limits).unwrap();
        let profile =
            ExecutionProfile::new(id, engine.clone(), engine.clone(), engine, id, &limits).unwrap();
        let node = Node::new(
            NodeFields::new("again".parse().unwrap(), Operation::Scope(id)),
            &limits,
        )
        .unwrap();
        let scope = Scope::new(
            ScopeFields {
                nodes: vec![node],
                ..ScopeFields::default()
            },
            &limits,
        )
        .unwrap();
        let mut fields = DocumentFields::new("test.cycle".into(), profile, id);
        fields.scopes.insert(id, scope);
        assert_eq!(scope_roles(&fields, &mut None), Err(Error::ScopeCycle));
    }
}
