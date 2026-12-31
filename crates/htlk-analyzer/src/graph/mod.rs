//! Scope-local expression admission, binding coverage, and full wait dependencies.
mod bindings;
#[cfg(test)]
mod tests;
mod waits;
use crate::{
    BuiltinType, EdgeDestination, EdgeSource, Expression, ExpressionAnalysis,
    ExpressionContext as C, ExpressionKind as E, ExpressionTypeEnvironment, FunctionId, Identifier,
    Library, NativeSchemas, NodeFields, Operation, Port, PromptTemplate, ScalarLiteral, Scope,
    ScopeContext, ScopeFields, TypeContext, ValueReference as R, ValueType, digest::Digest,
};
use ScopeVerificationErrorKind as K;
use bindings::Candidates;
use htlk_cbor::Limits;
use htlk_executable::cbor as htlk_cbor;
use std::collections::{BTreeMap, BTreeSet};
use waits::WaitGraph;

/// A canonical expression use site within one scope use.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExpressionSite {
    /// Scope input contract.
    Preconditions,
    /// Scope completion contract.
    Postconditions,
    /// Node admission guard.
    NodeGuard(Identifier),
    /// Node input contract.
    NodePreconditions(Identifier),
    /// Node result contract.
    NodePostconditions(Identifier),
    /// Pure node calculation.
    Eval(Identifier),
    /// Edge selection guard.
    EdgeGuard(Identifier),
    /// Whole-port edge type compatibility (no authored transform expression).
    EdgeBoundary(Identifier),
    /// The containing loop's termination expression for this body use.
    Until,
}

/// Events in the complete intra-scope wait graph, in stable canonical order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WaitVertex {
    /// Node guard resolution; precedes active input binding.
    Admission(Identifier),
    /// One node input binding.
    Input {
        /// Local node.
        node: Identifier,
        /// Local input port.
        port: Identifier,
    },
    /// Terminal node outcome and availability of its normal outputs.
    Outcome(Identifier),
    /// One public output binding.
    Output(Identifier),
    /// One loop-next binding.
    Next(Identifier),
    /// Loop termination after body/outgoing boundaries settle.
    Until,
    /// Scope completion, including its result contract.
    Completion,
}

/// One admitted whole-port edge boundary. Absence is preserved for the runtime
/// binding reducer; required node-input absence skips rather than becoming an
/// expression type error.
#[derive(Clone, Debug)]
pub struct EdgeBoundaryPlan {
    edge: Identifier,
    source: Port,
    destination: Port,
    analysis: ExpressionAnalysis,
}

impl EdgeBoundaryPlan {
    /// Canonical edge ID.
    pub fn edge(&self) -> &Identifier {
        &self.edge
    }

    /// Declared producer type and presence.
    pub fn source(&self) -> &Port {
        &self.source
    }

    /// Declared receiving type and presence.
    pub fn destination(&self) -> &Port {
        &self.destination
    }

    /// Value compatibility checks, with absence left to binding reduction.
    pub fn analysis(&self) -> &ExpressionAnalysis {
        &self.analysis
    }
}

/// Candidate group retained for runtime conditional uniqueness checks.
#[derive(Clone, Debug)]
pub struct BindingPlan {
    destination: WaitVertex,
    candidates: Vec<Identifier>,
    required: bool,
    exclusive: bool,
}

impl BindingPlan {
    /// Destination binding event.
    pub fn destination(&self) -> &WaitVertex {
        &self.destination
    }

    /// Candidate edges in canonical ID order.
    pub fn candidates(&self) -> &[Identifier] {
        &self.candidates
    }

    /// Whether the destination requires a present value.
    pub fn required(&self) -> bool {
        self.required
    }

    /// More than one selected guard must fail at runtime; no SAT proof is assumed.
    pub fn needs_uniqueness_check(&self) -> bool {
        self.candidates.len() > 1
    }

    /// Multiple candidates whose exclusivity is not established by bounded syntax.
    pub fn may_overlap(&self) -> bool {
        self.needs_uniqueness_check() && !self.exclusive
    }
}

/// Derived local verification data, not an alternative serialized graph.
#[derive(Clone, Debug)]
pub struct ScopeGraphPlan {
    vertices: Vec<WaitVertex>,
    dependencies: Vec<(usize, usize)>,
    topological_order: Vec<usize>,
    expressions: BTreeMap<ExpressionSite, ExpressionAnalysis>,
    environments: BTreeMap<ExpressionSite, ExpressionTypeEnvironment>,
    bindings: Vec<BindingPlan>,
    boundaries: Vec<EdgeBoundaryPlan>,
    bytes: usize,
}

impl ScopeGraphPlan {
    /// Canonically ordered wait events.
    pub fn vertices(&self) -> &[WaitVertex] {
        &self.vertices
    }

    /// Producer/prerequisite to consumer pairs indexing vertices.
    pub fn dependencies(&self) -> &[(usize, usize)] {
        &self.dependencies
    }

    /// Deterministic topological order; lower canonical vertex wins ties.
    pub fn topological_order(&self) -> &[usize] {
        &self.topological_order
    }

    /// Per-use-site expression analysis, including enforceable runtime obligations.
    pub fn expressions(&self) -> &BTreeMap<ExpressionSite, ExpressionAnalysis> {
        &self.expressions
    }

    /// Immutable declarations associated with one analyzed expression site.
    pub fn environment(&self, site: &ExpressionSite) -> Option<&ExpressionTypeEnvironment> {
        self.environments.get(site)
    }

    /// All destination candidate groups, including empty optional groups.
    pub fn bindings(&self) -> &[BindingPlan] {
        &self.bindings
    }

    /// Whole-port edge compatibility plans.
    pub fn boundaries(&self) -> &[EdgeBoundaryPlan] {
        &self.boundaries
    }
}

/// Redacted scope-verification failure with its canonical use site when available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeVerificationError {
    /// Canonical expression location.
    pub site: Option<ExpressionSite>,
    /// Canonical child-index path when an expression subtree is responsible.
    pub expression_path: Option<Vec<usize>>,
    /// Failure classification and retained cause.
    pub kind: ScopeVerificationErrorKind,
}

/// Semantic or resource failure during local scope admission.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScopeVerificationErrorKind {
    /// Document representation/linkage failed rechecking under the supplied limits.
    Document(Box<crate::DocumentError>),
    /// Representation/use-role failure.
    Graph(crate::GraphRecordError),
    /// Expression/name/type admission failure.
    Expression(Box<crate::ExpressionTypeError>),
    /// An expression root or port is absent from the owning graph context.
    UnknownReference,
    /// Missing/extra loop termination context.
    UseContext,
    /// A node guard depends on that node's own outcome.
    SelfOutcome,
    /// Required destination lacks even a candidate edge.
    MissingCandidate(WaitVertex),
    /// Multiple literal-true writers target one destination.
    UnconditionalWriters(WaitVertex),
    /// Complete wait graph has an intra-iteration cycle.
    Cycle,
    /// Child does not reach an explicit public/completion/loop observation.
    Unobservable(Identifier),
    /// Derived work/storage exceeds the supplied finite limits.
    Limit,
}

impl std::fmt::Display for ScopeVerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "scope verification at {:?} {:?}: {:?}",
            self.site, self.expression_path, self.kind
        )
    }
}

impl std::error::Error for ScopeVerificationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ScopeVerificationErrorKind::Document(e) => Some(e.as_ref()),
            ScopeVerificationErrorKind::Graph(e) => Some(e),
            ScopeVerificationErrorKind::Expression(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

fn error(kind: ScopeVerificationErrorKind) -> ScopeVerificationError {
    ScopeVerificationError {
        site: None,
        expression_path: None,
        kind,
    }
}

fn vertex_size(vertex: &WaitVertex) -> usize {
    let text = match vertex {
        WaitVertex::Admission(name)
        | WaitVertex::Outcome(name)
        | WaitVertex::Output(name)
        | WaitVertex::Next(name) => name.as_str().len(),
        WaitVertex::Input { node, port } => node.as_str().len().saturating_add(port.as_str().len()),
        WaitVertex::Until | WaitVertex::Completion => 0,
    };
    size_of::<WaitVertex>().saturating_add(text)
}

fn expression_error(e: impl Into<crate::ExpressionTypeError>) -> ScopeVerificationError {
    error(ScopeVerificationErrorKind::Expression(Box::new(e.into())))
}

struct Budget<'a> {
    bytes: usize,
    limits: &'a Limits,
}

impl Budget<'_> {
    fn port(&mut self, port: &Port) -> Result<Port, ScopeVerificationError> {
        let size = port
            .value_type()
            .encode(TypeContext::Value, self.limits)
            .map_err(expression_error)?
            .len();
        self.charge(size.saturating_add(size_of::<Port>()))?;
        Ok(port.clone())
    }

    fn charge(&mut self, bytes: usize) -> Result<(), ScopeVerificationError> {
        // Charge one byte per derived entry in addition to its associated data.
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| error(ScopeVerificationErrorKind::Limit))?;
        if self.bytes > self.limits.max_document_bytes {
            return Err(error(ScopeVerificationErrorKind::Limit));
        }
        Ok(())
    }
}

struct ScopeChecker<'a> {
    scope: &'a ScopeFields,
    nodes: BTreeMap<&'a Identifier, &'a NodeFields>,
    libraries: &'a BTreeMap<Digest, Library>,
    shared: &'a mut crate::type_check::SharedChecks,
    library_sizes: BTreeMap<Digest, usize>,
    templates: &'a BTreeMap<Digest, PromptTemplate>,
    schemas: &'a NativeSchemas,
    budget: Budget<'a>,
    regex: crate::RegexOptions,
    expressions: BTreeMap<ExpressionSite, ExpressionAnalysis>,
    environments: BTreeMap<ExpressionSite, ExpressionTypeEnvironment>,
    dependencies: BTreeSet<(WaitVertex, WaitVertex)>,
    current_path: Vec<usize>,
}

impl<'a> ScopeChecker<'a> {
    fn node(&self, name: &Identifier) -> Result<&'a NodeFields, ScopeVerificationError> {
        self.nodes
            .get(name)
            .copied()
            .ok_or_else(|| error(ScopeVerificationErrorKind::UnknownReference))
    }

    fn reference(
        &self,
        reference: &R,
        own: Option<&'a NodeFields>,
    ) -> Result<&'a Port, ScopeVerificationError> {
        let port = match reference {
            R::Input(name) => own
                .map_or(&self.scope.inputs, |node| &node.inputs)
                .get(name.as_str()),
            R::ScopeOutput(name) => own
                .map_or(&self.scope.outputs, |node| &node.outputs)
                .get(name.as_str()),
            R::Carried(name) | R::Next(name) => self.scope.carried.get(name.as_str()),
            R::Output { node, port } => self.node(node)?.outputs.get(port.as_str()),
        };
        port.ok_or_else(|| error(ScopeVerificationErrorKind::UnknownReference))
    }

    fn dependency(
        &mut self,
        from: WaitVertex,
        to: WaitVertex,
    ) -> Result<(), ScopeVerificationError> {
        self.budget
            .charge(vertex_size(&from).saturating_add(vertex_size(&to)))?;
        self.dependencies.insert((from, to));
        Ok(())
    }

    fn analyze(
        &mut self,
        site: ExpressionSite,
        expression: &Expression,
        context: C,
        own: Option<&'a NodeFields>,
        expected: &Port,
    ) -> Result<BTreeSet<WaitVertex>, ScopeVerificationError> {
        let result = self.analyze_inner(&site, expression, context, own, expected);
        result.map_err(|mut error| {
            error.site = Some(site);
            if error.expression_path.is_none() {
                error.expression_path = Some(self.current_path.clone());
            }
            error
        })
    }

    fn analyze_inner(
        &mut self,
        site: &ExpressionSite,
        expression: &Expression,
        context: C,
        own: Option<&'a NodeFields>,
        expected: &Port,
    ) -> Result<BTreeSet<WaitVertex>, ScopeVerificationError> {
        let (env, dependencies) = self.environment(expression, site, own)?;
        let analysis = crate::type_check::check_scoped(
            expression,
            context,
            &env,
            Some(expected),
            crate::type_check::ScopeChecks {
                options: crate::ExpressionAnalysisOptions {
                    schemas: Some(self.schemas),
                    regex: self.regex,
                },
                limits: self.budget.limits,
                shared: self.shared,
            },
        )
        .map_err(|diagnostic| {
            let mut error = expression_error(diagnostic.error);
            error.expression_path = Some(diagnostic.expression_path);
            error
        })?;
        self.budget.charge(
            analysis
                .stored_size(self.budget.limits)
                .map_err(expression_error)?,
        )?;
        self.expressions.insert(site.clone(), analysis);
        self.environments.insert(site.clone(), env);
        Ok(dependencies)
    }

    fn environment(
        &mut self,
        expression: &Expression,
        site: &ExpressionSite,
        own: Option<&'a NodeFields>,
    ) -> Result<(ExpressionTypeEnvironment, BTreeSet<WaitVertex>), ScopeVerificationError> {
        let mut env = ExpressionTypeEnvironment::default();
        let mut dependencies = BTreeSet::new();
        let mut pending = vec![(expression, Vec::new())];
        while let Some((expression, path)) = pending.pop() {
            self.current_path = path;
            self.budget.charge(size_of::<&Expression>())?;

            self.collect(expression, site, own, &mut env, &mut dependencies)?;
            for (index, child) in expression.children().enumerate().rev() {
                self.budget.charge(
                    size_of_val(self.current_path.as_slice()).saturating_add(size_of::<usize>()),
                )?;
                let mut path = self.current_path.clone();
                path.push(index);
                pending.push((child, path));
            }
        }
        self.current_path.clear();
        Ok((env, dependencies))
    }

    fn collect(
        &mut self,
        expression: &Expression,
        site: &ExpressionSite,
        own: Option<&'a NodeFields>,
        env: &mut ExpressionTypeEnvironment,
        dependencies: &mut BTreeSet<WaitVertex>,
    ) -> Result<(), ScopeVerificationError> {
        match expression.kind() {
            E::Ref { source, .. } => self.collect_reference(source, own, env, dependencies),
            E::Status(node) | E::Error(node) => self.collect_outcome(node, site, env, dependencies),
            E::Call {
                function: FunctionId::Library { library, .. },
                ..
            }
            | E::FunctionRef { library, .. } => self.library(*library, env),
            E::Render { template, .. } if !env.templates.contains_key(template) => {
                self.template(template, env)
            },
            _ => Ok(()),
        }
    }

    fn collect_reference(
        &mut self,
        source: &R,
        own: Option<&'a NodeFields>,
        env: &mut ExpressionTypeEnvironment,
        dependencies: &mut BTreeSet<WaitVertex>,
    ) -> Result<(), ScopeVerificationError> {
        if !env.references.contains_key(source) {
            let port = self.reference(source, own)?;
            let port = self.budget.port(port)?;
            env.references.insert(source.clone(), port);
        }
        match source {
            R::Output { node, .. } => {
                dependencies.insert(WaitVertex::Outcome(node.clone()));
            },
            R::ScopeOutput(name) if own.is_none() => {
                dependencies.insert(WaitVertex::Output(name.clone()));
            },
            R::Next(name) => {
                dependencies.insert(WaitVertex::Next(name.clone()));
            },
            _ => (),
        }
        Ok(())
    }

    fn collect_outcome(
        &self,
        node: &Identifier,
        site: &ExpressionSite,
        env: &mut ExpressionTypeEnvironment,
        dependencies: &mut BTreeSet<WaitVertex>,
    ) -> Result<(), ScopeVerificationError> {
        self.node(node)?;
        if matches!(site,ExpressionSite::NodeGuard(name) if name == node) {
            return Err(error(ScopeVerificationErrorKind::SelfOutcome));
        }
        env.outcomes.insert(node.clone());
        dependencies.insert(WaitVertex::Outcome(node.clone()));
        Ok(())
    }

    fn template(
        &mut self,
        template: &Digest,
        env: &mut ExpressionTypeEnvironment,
    ) -> Result<(), ScopeVerificationError> {
        let value = self
            .templates
            .get(template)
            .ok_or_else(|| error(ScopeVerificationErrorKind::UnknownReference))?;
        self.budget.charge(
            value
                .encode(self.budget.limits)
                .map_err(expression_error)?
                .len(),
        )?;
        env.templates.insert(*template, value.clone());
        Ok(())
    }

    fn library(
        &mut self,
        id: Digest,
        env: &mut ExpressionTypeEnvironment,
    ) -> Result<(), ScopeVerificationError> {
        if let std::collections::btree_map::Entry::Vacant(entry) = env.libraries.entry(id) {
            let library = self
                .libraries
                .get(&id)
                .ok_or_else(|| error(ScopeVerificationErrorKind::UnknownReference))?;
            // The manifest table and limits are fixed for this scope. Each
            // expression still pays its complete footprint, including hits.
            let size = match self.library_sizes.entry(id) {
                std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                std::collections::btree_map::Entry::Vacant(e) => *e.insert(
                    library
                        .encode(self.budget.limits)
                        .map_err(|e| expression_error(crate::ExpressionTypeError::from(e)))?
                        .len(),
                ),
            };
            self.budget.charge(size)?;
            entry.insert(library.clone());
        }
        Ok(())
    }
}

/// One scope use and its borrowed verification environment.
pub struct ScopeGraphRequest<'a> {
    /// Definition to verify.
    pub scope: &'a Scope,
    /// Ordinary or loop-body use of the definition.
    pub role: ScopeContext,
    /// Termination expression, present exactly for a loop-body use.
    pub until: Option<&'a Expression>,
    /// Available library definitions.
    pub libraries: &'a BTreeMap<Digest, Library>,
    /// Available prompt templates.
    pub templates: &'a BTreeMap<Digest, PromptTemplate>,
    /// Admitted schema validators.
    pub schemas: &'a NativeSchemas,
    /// Bounds for graph and expression analysis.
    pub limits: &'a Limits,
}

/// Verifies one actual ordinary-scope or loop-body use, including its complete
/// wait graph and observability. Loop bodies require that use's `until` expression;
/// reused bodies must be checked for every distinct termination use. Definition
/// linking, schema/MCP admission, and exact native-profile matching are separate
/// stages composed by the executable verifier.
///
/// # Errors
/// Returns names/types, candidate coverage, unconditional writer conflicts,
/// hidden cycles, unobservable children, use-context failures, or derived limits.
pub fn verify_scope_graph(
    request: ScopeGraphRequest<'_>,
) -> Result<ScopeGraphPlan, ScopeVerificationError> {
    verify_scope_graph_options(
        request,
        crate::RegexOptions::default(),
        &mut Default::default(),
    )
}

impl ScopeGraphRequest<'_> {
    fn validate(&self) -> Result<(), ScopeVerificationError> {
        self.scope
            .to_value(self.limits)
            .map_err(|e| error(K::Graph(e)))?;
        crate::context::scope(self.scope, self.role).map_err(|e| error(K::Graph(e)))?;
        if (self.role == ScopeContext::LoopBody) != self.until.is_some() {
            return Err(error(K::UseContext));
        }
        Ok(())
    }
}

fn verify_scope_graph_options(
    request: ScopeGraphRequest<'_>,
    regex: crate::RegexOptions,
    shared: &mut crate::type_check::SharedChecks,
) -> Result<ScopeGraphPlan, ScopeVerificationError> {
    request.validate()?;
    let ScopeGraphRequest {
        scope,
        role,
        until,
        libraries,
        templates,
        schemas,
        limits,
    } = request;
    let fields = scope.fields();
    let mut checker = ScopeChecker {
        scope: fields,
        nodes: fields.nodes.iter().map(|n| (n.id(), n.fields())).collect(),
        libraries,
        shared,
        library_sizes: BTreeMap::new(),
        templates,
        schemas,
        budget: Budget { bytes: 0, limits },
        regex,
        expressions: BTreeMap::new(),
        environments: BTreeMap::new(),
        dependencies: BTreeSet::new(),
        current_path: Vec::new(),
    };
    let boolean = Port::new(ValueType::builtin(BuiltinType::Boolean), true);
    let guard_context = C::Guard {
        loop_body: role == ScopeContext::LoopBody,
    };

    let mut graph = WaitGraph::new();
    let mut groups = Candidates::default();
    checker.boundaries(&mut graph, &mut groups, role)?;
    checker.contracts(&boolean, &mut graph)?;
    checker.check_nodes(&mut graph, &mut groups, guard_context, &boolean)?;
    let boundaries = checker.check_edges(&mut groups, guard_context, &boolean)?;
    let bindings = checker.bindings(groups, until.is_some())?;
    if let Some(until) = until {
        checker.termination(until, &boolean, &mut graph)?;
    }
    graph.finish(checker, bindings, boundaries)
}

impl<'a> ScopeChecker<'a> {
    fn boundaries(
        &mut self,
        graph: &mut WaitGraph,
        groups: &mut Candidates,
        role: ScopeContext,
    ) -> Result<(), ScopeVerificationError> {
        for (name, port) in self.scope.outputs.iter() {
            self.observe(graph, groups, WaitVertex::Output(name.clone()), port)?;
        }
        if role == ScopeContext::LoopBody {
            graph.vertices.insert(WaitVertex::Until);
            for (name, port) in self.scope.carried.iter() {
                self.observe(graph, groups, WaitVertex::Next(name.clone()), port)?;
            }
        }
        Ok(())
    }

    fn observe(
        &mut self,
        graph: &mut WaitGraph,
        groups: &mut Candidates,
        vertex: WaitVertex,
        port: &Port,
    ) -> Result<(), ScopeVerificationError> {
        graph.observed.insert(vertex.clone());
        self.budget.charge(vertex_size(&vertex).saturating_mul(3))?;
        groups.insert(vertex.clone(), (self.budget.port(port)?, Vec::new(), 0));
        graph.vertices.insert(vertex);
        Ok(())
    }

    fn contracts(
        &mut self,
        boolean: &Port,
        graph: &mut WaitGraph,
    ) -> Result<(), ScopeVerificationError> {
        let fields = self.scope;
        self.analyze(
            ExpressionSite::Preconditions,
            &fields.preconditions,
            C::Preconditions,
            None,
            boolean,
        )?;
        let post = self.analyze(
            ExpressionSite::Postconditions,
            &fields.postconditions,
            C::ScopePostconditions,
            None,
            boolean,
        )?;
        graph.observed.extend(post.iter().cloned());
        for dependency in post {
            self.dependency(dependency, WaitVertex::Completion)?;
        }
        Ok(())
    }

    fn check_nodes(
        &mut self,
        graph: &mut WaitGraph,
        groups: &mut Candidates,
        guard_context: C,
        boolean: &Port,
    ) -> Result<(), ScopeVerificationError> {
        for node in &self.scope.nodes {
            let n = node.fields();
            let id = node.id();
            let admission = self.node_waits(n, id, graph, groups)?;
            for dependency in self.analyze(
                ExpressionSite::NodeGuard(id.clone()),
                &n.guard,
                guard_context,
                None,
                boolean,
            )? {
                self.dependency(dependency, admission.clone())?;
            }

            self.node_contracts(n, id, boolean)?;
        }
        Ok(())
    }

    fn node_waits(
        &mut self,
        n: &NodeFields,
        id: &Identifier,
        graph: &mut WaitGraph,
        groups: &mut Candidates,
    ) -> Result<WaitVertex, ScopeVerificationError> {
        let admission = WaitVertex::Admission(id.clone());
        let outcome = WaitVertex::Outcome(id.clone());
        graph.vertices.insert(admission.clone());
        graph.vertices.insert(outcome.clone());
        self.dependency(admission.clone(), outcome.clone())?;
        self.dependency(outcome.clone(), WaitVertex::Completion)?;
        for (name, port) in n.inputs.iter() {
            let vertex = WaitVertex::Input {
                node: id.clone(),
                port: name.clone(),
            };
            graph.vertices.insert(vertex.clone());
            self.budget.charge(vertex_size(&vertex).saturating_mul(2))?;
            groups.insert(vertex.clone(), (self.budget.port(port)?, Vec::new(), 0));
            self.dependency(admission.clone(), vertex.clone())?;
            self.dependency(vertex, outcome.clone())?;
        }
        Ok(admission)
    }

    fn node_contracts(
        &mut self,
        n: &'a NodeFields,
        id: &Identifier,
        boolean: &Port,
    ) -> Result<(), ScopeVerificationError> {
        self.analyze(
            ExpressionSite::NodePreconditions(id.clone()),
            &n.preconditions,
            C::Preconditions,
            Some(n),
            boolean,
        )?;
        let post_context = match n.operation {
            Operation::Scope(_) => C::WrapperPostconditions,
            Operation::Loop { .. } => C::LoopPostconditions,
            _ => C::PrimitivePostconditions,
        };
        self.analyze(
            ExpressionSite::NodePostconditions(id.clone()),
            &n.postconditions,
            post_context,
            Some(n),
            boolean,
        )?;
        if let Operation::Eval(expression) = &n.operation {
            self.analyze(
                ExpressionSite::Eval(id.clone()),
                expression,
                C::Eval,
                Some(n),
                n.outputs
                    .get("value")
                    .ok_or_else(|| error(K::UnknownReference))?,
            )?;
        }
        Ok(())
    }

    fn termination(
        &mut self,
        until: &Expression,
        boolean: &Port,
        graph: &mut WaitGraph,
    ) -> Result<(), ScopeVerificationError> {
        for node in &self.scope.nodes {
            self.dependency(WaitVertex::Outcome(node.id().clone()), WaitVertex::Until)?;
        }
        let dependencies =
            self.analyze(ExpressionSite::Until, until, C::LoopUntil, None, boolean)?;
        graph.observed.extend(dependencies.iter().cloned());
        for dependency in dependencies {
            self.dependency(dependency, WaitVertex::Until)?;
        }
        self.dependency(WaitVertex::Until, WaitVertex::Completion)?;
        Ok(())
    }
}

fn exclusive_guards(a: &Expression, b: &Expression) -> bool {
    if matches!(a.kind(), E::Not(inner) if inner.as_ref() == b)
        || matches!(b.kind(), E::Not(inner) if inner.as_ref() == a)
        || matches!(a.kind(), E::Literal(ScalarLiteral::Boolean(false)))
        || matches!(b.kind(), E::Literal(ScalarLiteral::Boolean(false)))
    {
        return true;
    }
    fn equality(e: &Expression) -> Option<(&Expression, &ScalarLiteral)> {
        let E::Binary {
            operator: crate::BinaryOperator::Eq,
            left,
            right,
        } = e.kind()
        else {
            return None;
        };
        if let E::Literal(literal) = right.kind() {
            Some((left, literal))
        } else if let E::Literal(literal) = left.kind() {
            Some((right, literal))
        } else {
            None
        }
    }
    if let (Some((a, av)), Some((b, bv))) = (equality(a), equality(b)) {
        return a == b && std::mem::discriminant(av) == std::mem::discriminant(bv) && av != bv;
    }
    false
}

/// A use of a definition, rather than an exclusive role attached to its digest.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScopeUse {
    /// Root scope use.
    Root,
    /// A task or loop operation in an owning scope definition.
    Node {
        /// Owning scope definition.
        scope: Digest,
        /// Local invoking node.
        node: Identifier,
    },
}

/// Complete derived scope-use plans for an already assembled canonical document.
/// Equivalent uses share immutable plans; loop-until changes require independent
/// admission and observability checks.
pub struct GraphVerification {
    document: std::sync::Arc<crate::CanonicalDocument>,
    plans: BTreeMap<ScopeUse, (Digest, std::sync::Arc<ScopeGraphPlan>)>,
}

impl GraphVerification {
    /// Immutable document whose exact scope uses these plans describe.
    pub fn document(&self) -> &crate::CanonicalDocument {
        &self.document
    }

    /// Canonical use locations and the referenced definition/derived plan.
    pub fn plans(&self) -> impl ExactSizeIterator<Item = (&ScopeUse, Digest, &ScopeGraphPlan)> {
        self.plans
            .iter()
            .map(|(site, (digest, plan))| (site, *digest, plan.as_ref()))
    }

    /// A specific scope-use plan.
    pub fn plan(&self, site: &ScopeUse) -> Option<&ScopeGraphPlan> {
        self.plans.get(site).map(|(_, plan)| plan.as_ref())
    }
}

/// Graph admission failure tied to the actual definition use being checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphVerificationError {
    /// Scope use that failed; absent for document representation failures.
    pub scope_use: Option<ScopeUse>,
    /// Referenced scope definition, when available.
    pub scope: Option<Digest>,
    /// Underlying local semantic failure.
    pub cause: Box<ScopeVerificationError>,
}

impl std::fmt::Display for GraphVerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "graph verification at {:?}: {}",
            self.scope_use, self.cause
        )
    }
}

impl std::error::Error for GraphVerificationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

/// Checks all actual root/task/loop-body uses, retaining their derived plans.
/// Checks semantic document linkage, then expressions, binding compatibility,
/// wait cycles and observability, retaining the immutable source document.
///
/// # Errors
/// Returns structured local verification or aggregate derived-resource failures.
pub fn verify_graphs(
    document: &crate::CanonicalDocument,
    schemas: &NativeSchemas,
    limits: &Limits,
) -> Result<GraphVerification, GraphVerificationError> {
    crate::linkage::verify(document, limits).map_err(|e| GraphVerificationError {
        scope_use: None,
        scope: None,
        cause: Box::new(error(ScopeVerificationErrorKind::Document(Box::new(e)))),
    })?;
    verify_linked_graphs(
        std::sync::Arc::new(document.clone()),
        schemas,
        limits,
        None,
        &mut Default::default(),
    )
}

type PlanKey = (Digest, Option<Digest>);

#[derive(Default)]
pub(crate) struct PlanCache {
    plans: BTreeMap<PlanKey, SavedPlan>,
    bytes: usize,
}

struct SavedPlan {
    plan: std::sync::Arc<ScopeGraphPlan>,
    regex: crate::RegexOptions,
    schemas: std::sync::Arc<BTreeMap<String, Digest>>,
}

impl SavedPlan {
    fn matches(&self, fields: &crate::DocumentFields, regex: crate::RegexOptions) -> bool {
        // Scope and until keys bind the exact syntax. A library's key only
        // identifies its implementation, so compare the full manifests too.
        self.regex == regex
            && *self.schemas == fields.schema_uris
            && self.plan.environments.values().all(|env| {
                env.libraries
                    .iter()
                    .all(|(id, lib)| fields.libraries.get(id) == Some(lib))
                    && env
                        .templates
                        .iter()
                        .all(|(id, prompt)| fields.templates.get(id) == Some(prompt))
            })
    }
}

pub(crate) fn verify_linked_graphs(
    document: std::sync::Arc<crate::CanonicalDocument>,
    schemas: &NativeSchemas,
    limits: &Limits,
    mut session: Option<&mut PlanCache>,
    shared: &mut crate::type_check::SharedChecks,
) -> Result<GraphVerification, GraphVerificationError> {
    // Both entry points verify linkage (including representation bounds)
    // before handing off this same immutable document and limits.
    let fields = document.fields();
    let policy = linked_policy(fields, limits)?;
    let regex = crate::RegexOptions::from_policy(&policy.fields().evaluator_limits);

    let uses = scope_uses(fields);
    let mut schema_keys = None;
    let mut budget = Budget { bytes: 0, limits };
    let mut cache = BTreeMap::new();
    let mut plans = BTreeMap::new();
    for (site, scope, until) in uses {
        let wrap = |cause| GraphVerificationError {
            scope_use: Some(site.clone()),
            scope: Some(scope),
            cause: Box::new(cause),
        };

        let key = budget.plan_key(&site, scope, until).map_err(wrap)?;
        let plan = if let Some(plan) = cache.get(&key) {
            std::sync::Arc::clone(plan)
        } else {
            let saved = session
                .as_ref()
                .and_then(|s| s.plans.get(&key))
                .filter(|entry| entry.matches(fields, regex));
            let plan = match saved {
                Some(entry) => std::sync::Arc::clone(&entry.plan),
                None => std::sync::Arc::new(
                    verify_use(fields, scope, until, schemas, limits, (regex, shared))
                        .map_err(wrap)?,
                ),
            };
            // Each document pays for all its derived plans, including hits.
            budget.charge(plan.bytes).map_err(wrap)?;
            if let Some(session) = session.as_deref_mut() {
                session.save(
                    key,
                    &plan,
                    regex,
                    PlanSchemas {
                        fields,
                        keys: &mut schema_keys,
                    },
                    limits.max_document_bytes,
                );
            }
            cache.insert(key, std::sync::Arc::clone(&plan));
            plan
        };
        plans.insert(site, (scope, plan));
    }
    Ok(GraphVerification { document, plans })
}

impl Budget<'_> {
    fn plan_key(
        &mut self,
        site: &ScopeUse,
        scope: Digest,
        until: Option<&Expression>,
    ) -> Result<PlanKey, ScopeVerificationError> {
        self.charge(use_size(site))?;
        let digest = until
            .map(|e| e.encode(self.limits).map(|v| crate::digest::hash_bytes(&v)))
            .transpose()
            .map_err(expression_error)?;
        Ok((scope, digest))
    }
}

fn linked_policy(
    fields: &crate::DocumentFields,
    limits: &Limits,
) -> Result<crate::PolicyDocument, GraphVerificationError> {
    let policy = fields
        .documents
        .get(&fields.profile.policy_document())
        .ok_or_else(|| GraphVerificationError {
            scope_use: None,
            scope: None,
            cause: Box::new(error(ScopeVerificationErrorKind::UnknownReference)),
        })?;
    let policy = crate::PolicyDocument::decode(policy.as_bytes(), limits).map_err(|e| {
        GraphVerificationError {
            scope_use: None,
            scope: None,
            cause: Box::new(error(ScopeVerificationErrorKind::Document(Box::new(
                e.into(),
            )))),
        }
    })?;
    Ok(policy)
}

struct PlanSchemas<'a> {
    fields: &'a crate::DocumentFields,
    keys: &'a mut Option<std::sync::Arc<BTreeMap<String, Digest>>>,
}

impl PlanCache {
    fn save(
        &mut self,
        key: PlanKey,
        plan: &std::sync::Arc<ScopeGraphPlan>,
        regex: crate::RegexOptions,
        schemas: PlanSchemas<'_>,
        ceiling: usize,
    ) {
        if self.plans.contains_key(&key) {
            return;
        }
        let PlanSchemas {
            fields,
            keys: schema_keys,
        } = schemas;
        let size = if schema_keys.is_some() {
            0
        } else {
            fields.schema_uris.keys().fold(0usize, |sum, uri| {
                sum.saturating_add(uri.len()).saturating_add(128)
            })
        };
        let next = self
            .bytes
            .saturating_add(size)
            .saturating_add(plan.bytes)
            .saturating_add(256);
        if next <= ceiling {
            self.bytes = next;
            self.plans.insert(
                key,
                SavedPlan {
                    plan: std::sync::Arc::clone(plan),
                    regex,
                    schemas: std::sync::Arc::clone(
                        schema_keys
                            .get_or_insert_with(|| std::sync::Arc::new(fields.schema_uris.clone())),
                    ),
                },
            );
        }
    }
}

fn use_size(site: &ScopeUse) -> usize {
    size_of::<ScopeUse>()
        + match site {
            ScopeUse::Root => 0,
            ScopeUse::Node { node, .. } => node.as_str().len(),
        }
}

fn scope_uses(fields: &crate::DocumentFields) -> Vec<(ScopeUse, Digest, Option<&Expression>)> {
    let mut uses = vec![(ScopeUse::Root, fields.root_scope, None)];
    for (scope, definition) in &fields.scopes {
        for node in &definition.fields().nodes {
            let site = ScopeUse::Node {
                scope: *scope,
                node: node.id().clone(),
            };
            match &node.fields().operation {
                Operation::Scope(target) => uses.push((site, *target, None)),
                Operation::Loop { body, until, .. } => uses.push((site, *body, Some(until))),
                _ => (),
            }
        }
    }
    uses
}

fn verify_use(
    fields: &crate::DocumentFields,
    scope: Digest,
    until: Option<&Expression>,
    schemas: &NativeSchemas,
    limits: &Limits,
    checks: (crate::RegexOptions, &mut crate::type_check::SharedChecks),
) -> Result<ScopeGraphPlan, ScopeVerificationError> {
    let definition = fields
        .scopes
        .get(&scope)
        .ok_or_else(|| error(K::UnknownReference))?;
    verify_scope_graph_options(
        ScopeGraphRequest {
            scope: definition,
            role: if until.is_some() {
                ScopeContext::LoopBody
            } else {
                ScopeContext::Ordinary
            },
            until,
            libraries: &fields.libraries,
            templates: &fields.templates,
            schemas,
            limits,
        },
        checks.0,
        checks.1,
    )
}
