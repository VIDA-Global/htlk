//! Edge boundary analysis and candidate selection.
use super::*;
pub(super) type Candidates = BTreeMap<WaitVertex, (Port, Vec<Identifier>, usize)>;

impl WaitVertex {
    pub(crate) fn destination(edge: &crate::Edge) -> WaitVertex {
        match edge.destination() {
            EdgeDestination::Input { node, port } => WaitVertex::Input {
                node: node.clone(),
                port: port.clone(),
            },
            EdgeDestination::Output(port) => WaitVertex::Output(port.clone()),
            EdgeDestination::Next(port) => WaitVertex::Next(port.clone()),
        }
    }
}

impl ScopeChecker<'_> {
    pub(super) fn check_edges(
        &mut self,
        groups: &mut Candidates,
        guard_context: C,
        boolean: &Port,
    ) -> Result<Vec<EdgeBoundaryPlan>, ScopeVerificationError> {
        let mut boundaries = Vec::new();
        for edge in &self.scope.edges {
            let destination = WaitVertex::destination(edge);
            let port = self.candidate(groups, &destination, edge)?;
            let source = self.edge_source(edge, &destination)?;
            boundaries.push(self.boundary(edge, &source, port)?);
            for dependency in self.analyze(
                ExpressionSite::EdgeGuard(edge.id().clone()),
                edge.guard(),
                guard_context,
                None,
                boolean,
            )? {
                self.dependency(dependency, destination.clone())?;
            }
        }
        Ok(boundaries)
    }

    fn candidate<'g>(
        &mut self,
        groups: &'g mut Candidates,
        destination: &WaitVertex,
        edge: &crate::Edge,
    ) -> Result<&'g Port, ScopeVerificationError> {
        let group = groups
            .get_mut(destination)
            .ok_or_else(|| error(K::UnknownReference))?;
        self.budget.charge(edge.id().as_str().len())?;
        group.1.push(edge.id().clone());
        if matches!(
            edge.guard().kind(),
            E::Literal(ScalarLiteral::Boolean(true))
        ) {
            group.2 += 1;
        }
        Ok(&group.0)
    }

    fn edge_source(
        &mut self,
        edge: &crate::Edge,
        destination: &WaitVertex,
    ) -> Result<R, ScopeVerificationError> {
        let source = match edge.source() {
            EdgeSource::Input(port) => R::Input(port.clone()),
            EdgeSource::Output { node, port } => {
                self.dependency(WaitVertex::Outcome(node.clone()), destination.clone())?;
                R::Output {
                    node: node.clone(),
                    port: port.clone(),
                }
            },
            EdgeSource::Carried(port) => R::Carried(port.clone()),
        };
        Ok(source)
    }

    fn boundary(
        &mut self,
        edge: &crate::Edge,
        source: &R,
        port: &Port,
    ) -> Result<EdgeBoundaryPlan, ScopeVerificationError> {
        let limits = self.budget.limits;
        let source_port = self.budget.port(self.reference(source, None)?)?;
        let analysis = self.boundary_analysis(edge, &source_port, port)?;
        self.budget
            .charge(analysis.stored_size(limits).map_err(expression_error)?)?;
        Ok(EdgeBoundaryPlan {
            edge: edge.id().clone(),
            source: source_port,
            destination: self.budget.port(port)?,
            analysis,
        })
    }

    fn boundary_analysis(
        &mut self,
        edge: &crate::Edge,
        source_port: &Port,
        port: &Port,
    ) -> Result<ExpressionAnalysis, ScopeVerificationError> {
        let limits = self.budget.limits;
        let schemas = self.schemas;
        let mut env = ExpressionTypeEnvironment::default();
        let temporary = R::Input("source".parse().expect("static identifier"));
        env.references
            .insert(temporary.clone(), self.budget.port(source_port)?);
        let expression = Expression::new(
            E::Ref {
                source: temporary,
                path: Vec::new(),
            },
            limits,
        )
        .map_err(expression_error)?;
        let destination_copy = self.budget.port(port)?;
        let destination_value = Port::new(destination_copy.value_type().clone(), false);
        let analysis = crate::check_expression_with_schemas(
            &expression,
            C::Eval,
            &env,
            Some(&destination_value),
            schemas,
            limits,
        )
        .map_err(|e| {
            let mut e = expression_error(e);
            e.site = Some(ExpressionSite::EdgeBoundary(edge.id().clone()));
            e
        })?;
        Ok(analysis)
    }

    pub(super) fn bindings(
        &mut self,
        groups: Candidates,
        loop_body: bool,
    ) -> Result<Vec<BindingPlan>, ScopeVerificationError> {
        let fields = self.scope;
        let mut bindings = Vec::new();
        let edges: BTreeMap<_, _> = fields.edges.iter().map(|e| (e.id(), e.guard())).collect();
        for (destination, (port, candidates, unconditional)) in groups {
            if port.required() && candidates.is_empty() {
                return Err(error(K::MissingCandidate(destination)));
            }
            if unconditional > 1 {
                return Err(error(K::UnconditionalWriters(destination)));
            }
            if matches!(destination, WaitVertex::Output(_) | WaitVertex::Next(_)) {
                self.dependency(
                    destination.clone(),
                    if loop_body {
                        WaitVertex::Until
                    } else {
                        WaitVertex::Completion
                    },
                )?;
            }

            let exclusive = self.exclusive(&candidates, &edges)?;
            bindings.push(BindingPlan {
                destination,
                candidates,
                required: port.required(),
                exclusive,
            });
        }
        Ok(bindings)
    }

    fn exclusive(
        &mut self,
        candidates: &[Identifier],
        edges: &BTreeMap<&Identifier, &Expression>,
    ) -> Result<bool, ScopeVerificationError> {
        let limits = self.budget.limits;
        for (index, a) in candidates.iter().enumerate() {
            for b in &candidates[index + 1..] {
                let a = edges[a];
                let b = edges[b];
                self.budget.charge(
                    a.encode(limits)
                        .map_err(expression_error)?
                        .len()
                        .saturating_add(b.encode(limits).map_err(expression_error)?.len()),
                )?;
                if !exclusive_guards(a, b) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
