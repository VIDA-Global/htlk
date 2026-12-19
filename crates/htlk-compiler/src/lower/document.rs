use super::*;

impl Session<'_> {
    pub fn document(&mut self, name: &str, root: Digest) -> Result<CanonicalDocument> {
        self.charge()?;
        let compiler = self.compiler;
        let l = &compiler.config.limits;
        let mut out = DocumentFields::new(name.into(), self.compiler.config.profile.clone(), root);
        out.documents.insert(
            self.compiler.config.policy.digest(),
            self.compiler.config.policy.document().clone(),
        );
        self.collect_records(root, &mut out)?;
        self.include_schemas(&mut out)?;
        CanonicalDocument::new(out, l).map_err(crate::diagnostic::serialization)
    }

    fn collect_records(&mut self, root: Digest, out: &mut DocumentFields) -> Result<()> {
        let mut pending = BTreeSet::from([root]);
        let mut reached = BTreeSet::new();
        while let Some(id) = pending.pop_first() {
            self.charge()?;
            if !reached.insert(id) {
                continue;
            }
            self.include_record(id, out, &mut pending);
        }
        Ok(())
    }

    fn include_record(&self, id: Digest, out: &mut DocumentFields, pending: &mut BTreeSet<Digest>) {
        if let Some(scope) = self.pool.scopes.get(&id) {
            scope_dependencies(scope, pending);
            out.scopes.insert(id, scope.clone());
        } else if let Some(template) = self.pool.templates.get(&id) {
            out.templates.insert(id, template.clone());
        } else if let Some(binding) = self.pool.bindings.get(&id) {
            out.bindings.insert(id, binding.clone());
            self.binding_documents(binding, out);
        } else if let Some(library) = self.pool.libraries.get(&id) {
            out.libraries.insert(id, library.clone());
        }
    }

    fn binding_documents(&self, binding: &McpBinding, out: &mut DocumentFields) {
        for id in std::iter::once(binding.descriptor()).chain(binding.inference_evidence()) {
            out.documents.insert(id, self.pool.documents[&id].clone());
        }
    }

    fn include_schemas(&self, out: &mut DocumentFields) -> Result<()> {
        let l = self.l();
        let mut schemas = self.catalogs.schemas.clone();
        let mut roots = BTreeSet::new();
        for binding in out.bindings.values() {
            for id in binding.schema_roots() {
                let doc = &self.pool.documents[&id];
                let base = crate::analyzer::embedded_schema_base(doc, l)
                    .map_err(crate::diagnostic::schema)?;
                if schemas.get(&base).is_some_and(|old| old != doc) {
                    return Err(fail(
                        "C_SCHEMA",
                        "conflicting embedded schema retrieval root",
                    ));
                }
                roots.insert(base.clone());
                schemas.insert(base, doc.clone());
            }
        }
        if !roots.is_empty() {
            let catalog = crate::analyzer::SchemaCatalog::new(schemas.into_iter().collect(), l)
                .map_err(crate::diagnostic::schema)?;
            let roots = roots.iter().map(String::as_str).collect::<Vec<_>>();
            let closure = catalog
                .reference_closure(&roots, l)
                .map_err(crate::diagnostic::schema)?;
            for uri in closure.retrieval_uris() {
                let doc = catalog.document(uri).expect("closure retrieval");
                out.schema_uris.insert((*uri).into(), doc.digest());
                out.documents.insert(doc.digest(), doc.clone());
            }
        }
        Ok(())
    }
}

fn scope_dependencies(scope: &Scope, out: &mut BTreeSet<Digest>) {
    let f = scope.fields();
    expression_dependencies(&f.preconditions, out);
    expression_dependencies(&f.postconditions, out);
    for e in &f.edges {
        expression_dependencies(e.guard(), out);
    }
    for n in &f.nodes {
        let n = n.fields();
        for e in [&n.guard, &n.preconditions, &n.postconditions] {
            expression_dependencies(e, out);
        }
        match &n.operation {
            Operation::Eval(e) => expression_dependencies(e, out),
            Operation::Scope(d) => {
                out.insert(*d);
            },
            Operation::Loop { body, until, .. } => {
                out.insert(*body);
                expression_dependencies(until, out);
            },
            Operation::Mcp { binding, .. } => {
                out.insert(*binding);
            },
            Operation::Wait { .. } | Operation::Inspect(_) => {},
        }
    }
}

fn expression_dependencies(e: &Expression, out: &mut BTreeSet<Digest>) {
    match e.kind() {
        ExpressionKind::FunctionRef { library, .. } => {
            out.insert(*library);
        },
        ExpressionKind::Call {
            function: FunctionId::Library { library, .. },
            ..
        } => {
            out.insert(*library);
        },
        ExpressionKind::Render { template, .. } => {
            out.insert(*template);
        },
        _ => {},
    }
    for child in e.children() {
        expression_dependencies(child, out);
    }
}
