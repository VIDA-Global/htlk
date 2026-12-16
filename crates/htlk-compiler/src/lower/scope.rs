use super::*;
type Interfaces = (PortTable, PortTable, PortTable);
impl Session<'_> {
    pub(super) fn scope(
        &mut self,
        m: usize,
        b: &Block,
        interfaces: Option<Interfaces>,
    ) -> Result<Digest> {
        self.enter()?;
        let result = self.scope_inner(m, b, interfaces);
        self.budget.leave();
        result
    }
    fn scope_inner(
        &mut self,
        m: usize,
        b: &Block,
        interfaces: Option<Interfaces>,
    ) -> Result<Digest> {
        let interfaces = self.interfaces(m, b, interfaces)?;
        let scope = self.build_scope(m, b, interfaces)?;
        let id = scope
            .digest(self.l())
            .map_err(|e| fail("C_SERIALIZATION", e))?;
        self.node_sources(&scope, id, b);
        self.edge_sources(&scope, id, b);
        self.contract_sources(&scope, id, b);
        self.account(scope.encode(self.l()).map_err(graph_error)?.len())?;
        self.pool.scopes.insert(id, scope);
        self.report_limit()?;
        Ok(id)
    }
    fn interfaces(
        &mut self,
        m: usize,
        b: &Block,
        interfaces: Option<Interfaces>,
    ) -> Result<Interfaces> {
        Ok(match interfaces {
            Some(i) => i,
            None => (
                self.ports(m, b.inputs.as_ref())?,
                self.ports(m, b.outputs.as_ref())?,
                PortTable::default(),
            ),
        })
    }
    fn build_scope(
        &mut self,
        m: usize,
        b: &Block,
        (inputs, outputs, carried): Interfaces,
    ) -> Result<Scope> {
        let mut nodes = vec![];
        for n in b.nodes.iter().flatten() {
            nodes.push(self.node(m, n).map_err(|e| located(e, &n.span))?);
        }
        let edges = self.edges(m, b)?;
        Scope::new(
            ScopeFields {
                inputs,
                outputs,
                carried,
                nodes,
                edges,
                preconditions: self.condition(m, b.preconditions.as_ref())?,
                postconditions: self.condition(m, b.postconditions.as_ref())?,
                limits: self.limits(b)?,
            },
            self.l(),
        )
        .map_err(graph_error)
    }
    fn edges(&mut self, m: usize, b: &Block) -> Result<Vec<Edge>> {
        let mut edges = vec![];
        for e in b.edges.iter().flatten() {
            let from = edge_source(e)?;
            let to = edge_destination(e)?;
            edges.push(
                Edge::new(identifier(&e.value.id)?, from, to)
                    .with_guard(self.condition(m, e.value.guard.as_ref())?),
            );
        }
        Ok(edges)
    }
    fn node_sources(&mut self, scope: &Scope, id: Digest, b: &Block) {
        for (i, n) in scope.fields().nodes.iter().enumerate() {
            let source = b
                .nodes
                .as_ref()
                .and_then(|ns| ns.iter().find(|s| s.value.id == n.id().as_str()))
                .expect("lowered source node");
            let path = format!("/scopes/{id}/nodes/{i}");
            self.source_map.push(SourceMapEntry {
                canonical_path: path.clone(),
                span: source.span.clone(),
                declaration_name: None,
            });
            if let Some(d) = &source.value.options.description {
                self.documentation.insert(path.clone(), d.clone());
            }
            self.expression_sources(&path, n.fields(), &source.value);
        }
    }
    fn edge_sources(&mut self, scope: &Scope, id: Digest, b: &Block) {
        for (i, e) in scope.fields().edges.iter().enumerate() {
            let source = b
                .edges
                .as_ref()
                .and_then(|es| es.iter().find(|s| s.value.id == e.id().as_str()))
                .expect("lowered source edge");
            let path = format!("/scopes/{id}/edges/{i}");
            self.source_map.push(SourceMapEntry {
                canonical_path: path.clone(),
                span: source.span.clone(),
                declaration_name: None,
            });
            if let Some(d) = &source.value.description {
                self.documentation.insert(path.clone(), d.clone());
            }
            if let Some(authored) = &source.value.guard {
                crate::provenance::expression(
                    &format!("{path}/guard"),
                    e.guard(),
                    authored,
                    &mut self.source_map,
                );
            }
        }
    }
    fn contract_sources(&mut self, scope: &Scope, id: Digest, b: &Block) {
        for (name, e) in [
            ("preconditions", b.preconditions.as_ref()),
            ("postconditions", b.postconditions.as_ref()),
        ] {
            if let Some(e) = e {
                let normalized = if name == "preconditions" {
                    &scope.fields().preconditions
                } else {
                    &scope.fields().postconditions
                };
                crate::provenance::expression(
                    &format!("/scopes/{id}/{name}"),
                    normalized,
                    e,
                    &mut self.source_map,
                );
            }
        }
    }
    fn expression_sources(&mut self, path: &str, normalized: &NodeFields, n: &AstNode) {
        for (suffix, value, e) in [
            ("guard", &normalized.guard, n.options.guard.as_ref()),
            (
                "preconditions",
                &normalized.preconditions,
                n.options.preconditions.as_ref(),
            ),
            (
                "postconditions",
                &normalized.postconditions,
                n.options.postconditions.as_ref(),
            ),
        ] {
            if let Some(e) = e {
                crate::provenance::expression(
                    &format!("{path}/{suffix}"),
                    value,
                    e,
                    &mut self.source_map,
                );
            }
        }
        if let (AstOperation::Eval(_, source), Operation::Eval(value)) =
            (&n.operation, &normalized.operation)
        {
            crate::provenance::expression(
                &format!("{path}/operation/1"),
                value,
                source,
                &mut self.source_map,
            );
        }
        if let (Some(source), Operation::Loop { until, .. }) =
            (&n.options.until, &normalized.operation)
        {
            crate::provenance::expression(
                &format!("{path}/operation/3"),
                until,
                source,
                &mut self.source_map,
            );
        }
    }
}
fn edge_source(e: &Located<AstEdge>) -> Result<EdgeSource> {
    Ok(
        match e
            .value
            .from
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["inputs", port] => EdgeSource::Input(identifier(port)?),
            ["carried", port] => EdgeSource::Carried(identifier(port)?),
            [node, "outputs", port] => EdgeSource::Output {
                node: identifier(node)?,
                port: identifier(port)?,
            },
            _ => return Err(located(fail("C_BINDING", "invalid edge source"), &e.span)),
        },
    )
}
fn edge_destination(e: &Located<AstEdge>) -> Result<EdgeDestination> {
    Ok(
        match e
            .value
            .to
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["outputs", port] => EdgeDestination::Output(identifier(port)?),
            ["next", port] => EdgeDestination::Next(identifier(port)?),
            [node, "inputs", port] => EdgeDestination::Input {
                node: identifier(node)?,
                port: identifier(port)?,
            },
            _ => {
                return Err(located(
                    fail("C_BINDING", "invalid edge destination"),
                    &e.span,
                ));
            }
        },
    )
}
