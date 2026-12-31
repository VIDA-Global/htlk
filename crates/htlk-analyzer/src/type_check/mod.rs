//! Static expression analysis, separate from evaluation and graph admission.

mod accounting;
mod calls;
mod compatibility;
mod inference;
mod projection;
mod resolution;
#[cfg(test)]
mod tests;
mod unification;
use crate::digest::Digest;
use crate::{
    BinaryOperator as B, BuiltinType as P, CoreFunction as C, Expression, ExpressionContext,
    ExpressionKind as E, FunctionId, FunctionSignature, Identifier, Library, PathStep, Port,
    PromptTemplate, ScalarLiteral as L, TypeContext, ValueReference, ValueType as T,
    ValueTypeKind as K,
};
use htlk_cbor::{LimitKind, Limits};
use htlk_executable::cbor as htlk_cbor;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

/// Declarations visible at one expression location. The graph verifier constructs
/// this environment from the owning scope/node; source expressions cannot extend it.
#[derive(Clone, Debug, Default)]
pub struct ExpressionTypeEnvironment {
    /// Exact value roots available in this location.
    pub references: BTreeMap<ValueReference, Port>,
    /// Permitted child outcome names.
    pub outcomes: BTreeSet<Identifier>,
    /// Complete library manifests keyed by implementation identity.
    pub libraries: BTreeMap<Digest, Library>,
    /// Local templates keyed by content identity.
    pub templates: BTreeMap<Digest, PromptTemplate>,
}

/// Focused semantic backend controls; whole-document checks use policy ceilings.
#[derive(Clone, Copy, Default)]
pub struct ExpressionAnalysisOptions<'a> {
    /// Immutable schemas for conservative refinement and original-root projection.
    pub schemas: Option<&'a crate::NativeSchemas>,
    /// Literal regex compiler ceilings.
    pub regex: crate::RegexOptions,
}

/// Actual-value checks required where static types cannot establish compatibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeTypeCheckKind {
    /// An optional expression must produce a present value at this use site.
    Present,
    /// Validate the actual value against this ordinary port constraint.
    Value(Port),
    /// Validate actual scalar operand representations for this comparison.
    Comparison(B),
    /// Validate the operand accepted by core length.
    Length,
    /// Apply a typed field/index projection, including union-variant presence.
    Projection {
        /// Static source type.
        source: T,
        /// Literal field or index.
        step: PathStep,
    },
    /// Schema-aware field typing still needs a location-aware schema projection plan.
    SchemaProjection {
        /// Original schema root identity.
        schema: Digest,
        /// Literal projection step.
        step: PathStep,
    },
}

/// A runtime obligation attached to a canonical AST location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeTypeCheck {
    /// Child-index path: call/list/record/render arguments use their canonical order;
    /// binary operands are 0/1, unary/get operands are 0. Empty means the root.
    pub expression_path: Vec<usize>,
    /// Required actual-value behavior.
    pub kind: RuntimeTypeCheckKind,
}

/// Inferred metadata for a canonical AST node. Callable metadata may contain a
/// function type; it is never an ordinary application value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionNodeType {
    /// Canonical child-index path.
    pub expression_path: Vec<usize>,
    /// Inferred type and whether a successful expression can be absent.
    pub port: Port,
    /// True only for a direct static function-reference argument.
    pub callable: bool,
    /// Value construction/projection retains schema-origin information internally.
    pub schema_derived: bool,
}

/// A native call's fully instantiated boundary, after generic inference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionCallType {
    /// Canonical child-index path of the call or originating static callback reference.
    pub expression_path: Vec<usize>,
    /// Declared implementation identity.
    pub library: Digest,
    /// Exact declared function name.
    pub name: Identifier,
    /// Positional parameter constraints, including static callback signatures.
    pub parameters: Vec<Port>,
    /// Result value and presence constraint.
    pub returns: Port,
    /// Admitted direct function-reference arguments, in positional order.
    pub callbacks: Vec<ExpressionCallbackType>,
}

/// A direct callback's identity and independently instantiated actual signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionCallbackType {
    /// Canonical location of the original static function reference, preserved
    /// when it is forwarded through higher-order native invocations.
    pub expression_path: Vec<usize>,
    /// Position in the enclosing native call's parameter list.
    pub argument_index: usize,
    /// Exact callback implementation identity.
    pub library: Digest,
    /// Declared callback name.
    pub name: Identifier,
    /// Actual concrete function type, including parameter and return presence.
    pub signature: T,
}

/// Static analysis result, not a verified executable or an automatically enforced
/// runtime plan. Schema projection obligations must be resolved by the schema layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionAnalysis {
    result: Port,
    boundary: Option<Port>,
    nodes: Vec<ExpressionNodeType>,
    checks: Vec<RuntimeTypeCheck>,
    calls: Vec<ExpressionCallType>,
    projection_roots: BTreeSet<Vec<usize>>,
}

impl ExpressionAnalysis {
    /// Inferred root type and presence, independent of an expected boundary type.
    pub fn result(&self) -> &Port {
        &self.result
    }

    /// Declared result boundary, independently enforced on successful evaluation.
    pub fn boundary(&self) -> Option<&Port> {
        self.boundary.as_ref()
    }

    /// Node metadata sorted by canonical child-index path.
    pub fn nodes(&self) -> &[ExpressionNodeType] {
        &self.nodes
    }

    /// Runtime obligations ordered by canonical AST path, preserving admission
    /// order among checks attached to the same node.
    pub fn runtime_checks(&self) -> &[RuntimeTypeCheck] {
        &self.checks
    }

    /// Runtime obligations for one exact canonical child-index path.
    pub fn checks_at(&self, path: &[usize]) -> &[RuntimeTypeCheck] {
        let start = self
            .checks
            .partition_point(|check| check.expression_path.as_slice() < path);
        let end = start
            + self.checks[start..]
                .partition_point(|check| check.expression_path.as_slice() == path);
        &self.checks[start..end]
    }

    /// Instantiated native call boundaries in canonical AST path order.
    pub fn calls(&self) -> &[ExpressionCallType] {
        &self.calls
    }

    /// Whether this node must retain its original schema root for projection.
    pub fn retains_schema_root(&self, path: &[usize]) -> bool {
        self.projection_roots.contains(path)
    }
}

/// Resolves all branches and infers expression/call types under the supplied
/// declarations. `expected` supplies an optional result-boundary constraint and
/// may resolve otherwise unconstrained generic/empty-list element types.
///
/// # Errors
/// Rejects unknown names, invalid operands/projections, disjoint argument types,
/// ambiguous/unresolved/recursive generic inference, incompatible callbacks,
/// callable values outside argument positions, or resource failures.
pub fn check_expression(
    expression: &Expression,
    context: ExpressionContext,
    environment: &ExpressionTypeEnvironment,
    expected: Option<&Port>,
    limits: &Limits,
) -> Result<ExpressionAnalysis, ExpressionTypeError> {
    Checker::new(
        context,
        environment,
        ExpressionAnalysisOptions::default(),
        limits,
    )
    .analyze(expression, expected)
}

/// Analyzes with conservative schema representation-family refinements, retaining
/// original-root projection obligations for exact native validation at execution.
///
/// # Errors
/// Returns static name/type failures, schema admission failures, or derived limits.
pub fn check_expression_diagnostic(
    expression: &Expression,
    context: ExpressionContext,
    environment: &ExpressionTypeEnvironment,
    expected: Option<&Port>,
    schemas: Option<&crate::NativeSchemas>,
    limits: &Limits,
) -> Result<ExpressionAnalysis, ExpressionDiagnostic> {
    check_expression_with_options(
        expression,
        context,
        environment,
        expected,
        ExpressionAnalysisOptions {
            schemas,
            ..Default::default()
        },
        limits,
    )
}

/// Checks every expression branch with explicit immutable backend controls.
///
/// # Errors
/// Returns located static failures or finite inference/backend limit failures.
pub fn check_expression_with_options(
    expression: &Expression,
    context: ExpressionContext,
    environment: &ExpressionTypeEnvironment,
    expected: Option<&Port>,
    options: ExpressionAnalysisOptions<'_>,
    limits: &Limits,
) -> Result<ExpressionAnalysis, ExpressionDiagnostic> {
    check_scoped(
        expression,
        context,
        environment,
        expected,
        ScopeChecks {
            options,
            limits,
            shared: &mut SharedChecks::default(),
        },
    )
}

// Bound the lifetime to one analysis session. These entries can save
// conversion work but never stand in for a different input or a budget.
#[derive(Default)]
pub(crate) struct SharedChecks {
    literals: LiteralChecks,
    libraries: accounting::Libraries,
}

// A scope may use one expensive literal in many different guards. Retain
// only successful syntax and size checks, never a matcher or a decision.
#[derive(Default)]
pub(crate) struct LiteralChecks {
    entries: BTreeSet<(String, String)>,
    bounds: Option<crate::RegexOptions>,
    bytes: usize,
}

impl LiteralChecks {
    fn validate(
        &mut self,
        key: &(String, String),
        options: crate::RegexOptions,
    ) -> Result<(), ExpressionTypeError> {
        if self.bounds == Some(options) && self.entries.contains(key) {
            return Ok(());
        }
        crate::validate_regex(&key.0, &key.1, options).map_err(ExpressionTypeError::Regex)?;
        if self.bounds != Some(options) {
            *self = Self {
                bounds: Some(options),
                ..Self::default()
            };
        }
        let bytes = key.0.len().saturating_add(key.1.len());
        if self.entries.len() < 128 && bytes <= 65536 - self.bytes {
            self.bytes += bytes;
            self.entries.insert(key.clone());
        }
        Ok(())
    }
}

pub(crate) struct ScopeChecks<'a> {
    pub options: ExpressionAnalysisOptions<'a>,
    pub limits: &'a Limits,
    pub shared: &'a mut SharedChecks,
}

pub(crate) fn check_scoped(
    expression: &Expression,
    context: ExpressionContext,
    environment: &ExpressionTypeEnvironment,
    expected: Option<&Port>,
    checks: ScopeChecks<'_>,
) -> Result<ExpressionAnalysis, ExpressionDiagnostic> {
    let ScopeChecks { options, limits, shared } = checks;
    let mut location = None;

    let mut checker = Checker::new(context, environment, options, limits);
    checker.diagnostic = Some(&mut location);
    checker.shared = Some(shared);
    checker
        .analyze(expression, expected)
        .map_err(|error| ExpressionDiagnostic {
            expression_path: location.unwrap_or_default(),
            error,
        })
}

/// Redacted static failure with a canonical child-index location. An empty path
/// denotes the expression boundary (including whole-expression constraints).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionDiagnostic {
    /// Canonical child-index path within the supplied expression.
    pub expression_path: Vec<usize>,
    /// Underlying static failure, without submitted operand values.
    pub error: ExpressionTypeError,
}

impl fmt::Display for ExpressionDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "expression at {:?}: {}",
            self.expression_path, self.error
        )
    }
}

impl std::error::Error for ExpressionDiagnostic {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Analyzes with conservative schema representation-family refinements, retaining
/// original-root projection obligations for exact native validation at execution.
///
/// # Errors
/// Returns static name/type failures, schema admission failures, or derived limits.
pub fn check_expression_with_schemas(
    expression: &Expression,
    context: ExpressionContext,
    environment: &ExpressionTypeEnvironment,
    expected: Option<&Port>,
    schemas: &crate::NativeSchemas,
    limits: &Limits,
) -> Result<ExpressionAnalysis, ExpressionTypeError> {
    Checker::new(
        context,
        environment,
        ExpressionAnalysisOptions {
            schemas: Some(schemas),
            ..Default::default()
        },
        limits,
    )
    .analyze(expression, expected)
}

/// Checks a guard/contract as Boolean while retaining any required presence checks.
///
/// # Errors
/// Returns the same errors as check_expression, including non-Boolean conditions.
pub fn check_condition(
    expression: &Expression,
    context: ExpressionContext,
    environment: &ExpressionTypeEnvironment,
    limits: &Limits,
) -> Result<ExpressionAnalysis, ExpressionTypeError> {
    check_expression(
        expression,
        context,
        environment,
        Some(&Port::new(T::builtin(P::Boolean), true)),
        limits,
    )
}

fn schema_head(ty: &T) -> bool {
    matches!(ty.kind(), K::Schema(_))
        || matches!(ty.kind(),K::Union(types) if types.iter().any(|ty|matches!(ty.kind(),K::Schema(_))))
}

/// Concrete callback compatibility with ordered input and inference work.
/// Keeping the charges separate lets runtime preserve failure precedence and
/// meter state when a budget is exhausted while preparing either input type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackCompatibility {
    input_work: [u64; 2],
    analysis_work: u64,
    result: Result<(), ExpressionTypeError>,
}

impl CallbackCompatibility {
    /// Ordered charges for actual and expected type preparation. A failed input
    /// charge may exceed the supplied allowance; later charges remain zero.
    pub fn input_work(&self) -> [u64; 2] {
        self.input_work
    }

    /// Compatibility-walk work, capped at the remaining allowance.
    pub fn analysis_work(&self) -> u64 {
        self.analysis_work
    }

    /// Consumes the report and returns its semantic result.
    ///
    /// # Errors
    /// Returns invalid types, unresolved variables, incompatibility or limits.
    pub fn into_result(self) -> Result<(), ExpressionTypeError> {
        self.result
    }
}

/// Checks concrete callback compatibility under a finite work budget.
/// Runtime adapters apply the ordered charges even when compatibility fails.
pub fn callback_compatibility(
    actual: &T,
    expected: &T,
    limits: &Limits,
    maximum_work: u64,
) -> CallbackCompatibility {
    let mut report = CallbackCompatibility {
        input_work: [0; 2],
        analysis_work: 0,
        result: Ok(()),
    };
    let mut remaining = maximum_work;
    for (index, ty) in [actual, expected].into_iter().enumerate() {
        let bytes = match ty.encode(TypeContext::Signature, limits) {
            Ok(v) => v,
            Err(e) => {
                report.result = Err(e.into());
                return report;
            },
        };
        report.input_work[index] = bytes.len() as u64;
        if report.input_work[index] > remaining {
            report.result = Err(ExpressionTypeError::InferenceLimit);
            return report;
        }
        remaining -= report.input_work[index];
        if has_variable(ty) {
            report.result = Err(ExpressionTypeError::UnresolvedGeneric);
            return report;
        }
    }
    let environment = ExpressionTypeEnvironment::default();
    let mut checker = Checker::new(
        ExpressionContext::Eval,
        &environment,
        ExpressionAnalysisOptions::default(),
        limits,
    );
    checker.combined_limit = Some(usize::try_from(remaining).unwrap_or(usize::MAX));
    let result = checker.compatible(actual, expected, 0);
    let used = (checker.work as u64).saturating_add(checker.bytes as u64);
    report.result = match result {
        Ok(Match::Yes) => Ok(()),
        Ok(_) => Err(ExpressionTypeError::CallbackMismatch),
        Err(error) => Err(error),
    };
    report.analysis_work = used.min(remaining);
    report
}

fn bound(e: crate::record_accounting::EncodingLimitError) -> ExpressionTypeError {
    ExpressionTypeError::LimitExceeded {
        limit: e.limit,
        maximum: e.maximum,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    Yes,
    Runtime,
    Never,
}

struct Constraint {
    path: Vec<usize>,
    actual: Port,
    expected: Port,
    callback: bool,
}

enum OperationConstraint {
    Compare(Vec<usize>, B, T, T),
    Length(Vec<usize>, T),
}

// Repeated inference of the same type must pay its full wire
// size each time. Within an immutable limits context we can measure it once.
#[derive(Default)]
struct SignatureSizes {
    builtins: BTreeMap<&'static str, usize>,
    recent: Vec<(T, usize)>,
}

impl SignatureSizes {
    fn measure(&mut self, ty: &T, limits: &Limits) -> Result<usize, ExpressionTypeError> {
        let K::Builtin(kind) = ty.kind() else {
            if let Some((_, size)) = self.recent.iter().rev().find(|(prior, _)| prior == ty) {
                return Ok(*size);
            }
            let size = ty.encode(TypeContext::Signature, limits)?.len();
            // Bound both linear search and retained type trees. Larger types
            // use the ordinary encoder without retaining a duplicate.
            if size <= 1024 {
                if self.recent.len() == 8 {
                    self.recent.remove(0);
                }
                self.recent.push((ty.clone(), size));
            }
            return Ok(size);
        };
        if let Some(&size) = self.builtins.get(kind.as_str()) {
            return Ok(size);
        }
        let size = ty.encode(TypeContext::Signature, limits)?.len();
        self.builtins.insert(kind.as_str(), size);
        Ok(size)
    }
}

struct Checker<'a> {
    sizes: SignatureSizes,
    context: ExpressionContext,
    environment: &'a ExpressionTypeEnvironment,
    limits: &'a Limits,
    work: usize,
    bytes: usize,
    serial: usize,
    bindings: BTreeMap<Identifier, T>,
    mandatory: BTreeSet<Identifier>,
    holes: BTreeSet<Identifier>,
    nodes: Vec<ExpressionNodeType>,
    checks: Vec<RuntimeTypeCheck>,
    calls: Vec<ExpressionCallType>,
    constraints: Vec<Constraint>,
    operations: Vec<OperationConstraint>,
    deferred: Vec<(T, T, usize)>,
    combined_limit: Option<usize>,
    schemas: Option<&'a crate::NativeSchemas>,
    regex: crate::RegexOptions,
    shared: Option<&'a mut SharedChecks>,
    regex_literals: BTreeSet<(String, String)>,
    diagnostic: Option<&'a mut Option<Vec<usize>>>,
}

impl<'a> Checker<'a> {
    fn new(
        context: ExpressionContext,
        environment: &'a ExpressionTypeEnvironment,
        options: ExpressionAnalysisOptions<'a>,
        limits: &'a Limits,
    ) -> Self {
        Self {
            context,
            environment,
            limits,
            work: 0,
            bytes: 0,
            serial: 0,
            bindings: BTreeMap::new(),
            mandatory: BTreeSet::new(),
            holes: BTreeSet::new(),
            nodes: Vec::new(),
            checks: Vec::new(),
            calls: Vec::new(),
            constraints: Vec::new(),
            operations: Vec::new(),
            deferred: Vec::new(),
            combined_limit: None,
            schemas: options.schemas,
            regex: options.regex,
            shared: None,
            sizes: Default::default(),
            regex_literals: BTreeSet::new(),
            diagnostic: None,
        }
    }

    fn mark_error(&mut self, path: &[usize]) {
        if let Some(slot) = self.diagnostic.as_deref_mut()
            && slot.is_none()
        {
            *slot = Some(path.to_vec());
        }
    }

    fn solve_deferred(&mut self) -> Result<(), ExpressionTypeError> {
        loop {
            let before = self.bindings.len();
            for (formal, actual, depth) in std::mem::take(&mut self.deferred) {
                self.unify(&formal, &actual, depth)?;
            }
            if self.deferred.is_empty() {
                return Ok(());
            }
            // Another pass can only narrow an unresolved union after a new binding.
            if self.bindings.len() == before {
                return Err(ExpressionTypeError::AmbiguousGeneric);
            }
        }
    }

    fn lookup_cost(&mut self, key_bytes: usize, count: usize) -> Result<(), ExpressionTypeError> {
        self.step(0)?;
        let levels = (usize::BITS - count.leading_zeros()).max(1) as usize;
        self.account(
            key_bytes
                .checked_add(1)
                .and_then(|n| n.checked_mul(levels))
                .ok_or(ExpressionTypeError::InferenceLimit)?,
        )
    }

    fn field<'b>(
        &mut self,
        fields: &'b [(String, Port)],
        key: &str,
    ) -> Result<Option<&'b Port>, ExpressionTypeError> {
        self.lookup_cost(key.len(), fields.len())?;
        Ok(fields
            .binary_search_by(|(name, _)| {
                name.len()
                    .cmp(&key.len())
                    .then_with(|| name.as_str().cmp(key))
            })
            .ok()
            .map(|i| &fields[i].1))
    }

    fn account(&mut self, bytes: usize) -> Result<(), ExpressionTypeError> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .ok_or(ExpressionTypeError::InferenceLimit)?;
        if self.bytes > self.limits.max_document_bytes {
            return Err(ExpressionTypeError::InferenceLimit);
        }
        self.combined_budget()
    }

    fn step(&mut self, depth: usize) -> Result<(), ExpressionTypeError> {
        if depth > self.limits.max_depth {
            return Err(ExpressionTypeError::LimitExceeded {
                limit: LimitKind::Depth,
                maximum: self.limits.max_depth,
            });
        }
        self.work = self
            .work
            .checked_add(1)
            .ok_or(ExpressionTypeError::InferenceLimit)?;
        if self.work > self.limits.max_document_bytes {
            return Err(ExpressionTypeError::InferenceLimit);
        }
        self.combined_budget()
    }

    fn combined_budget(&self) -> Result<(), ExpressionTypeError> {
        if self.combined_limit.is_some_and(|maximum| {
            self.work
                .checked_add(self.bytes)
                .is_none_or(|total| total > maximum)
        }) {
            return Err(ExpressionTypeError::InferenceLimit);
        }
        Ok(())
    }

    fn copy_type(&mut self, ty: &T) -> Result<T, ExpressionTypeError> {
        self.charge_type(ty)?;
        Ok(ty.clone())
    }

    fn charge_type(&mut self, ty: &T) -> Result<(), ExpressionTypeError> {
        let size = self.sizes.measure(ty, self.limits)?;
        self.account(size)
    }

    fn copy_port(&mut self, p: &Port) -> Result<Port, ExpressionTypeError> {
        Ok(Port::new(self.copy_type(p.value_type())?, p.required()))
    }

    fn make(&mut self, kind: K) -> Result<T, ExpressionTypeError> {
        self.step(0)?;
        Ok(T::new(kind, TypeContext::Signature, self.limits)?)
    }

    fn child(&mut self, path: &[usize], index: usize) -> Result<Vec<usize>, ExpressionTypeError> {
        self.step(path.len() + 1)?;
        let mut p = Vec::new();
        p.try_reserve_exact(path.len() + 1).map_err(allocation)?;
        p.extend_from_slice(path);
        p.push(index);
        Ok(p)
    }

    fn fresh(&mut self, mandatory: bool) -> Result<T, ExpressionTypeError> {
        self.step(0)?;
        let name = Identifier::new(format!("t{}", self.serial))
            .map_err(|_| ExpressionTypeError::InferenceLimit)?;
        self.serial = self
            .serial
            .checked_add(1)
            .ok_or(ExpressionTypeError::InferenceLimit)?;
        if mandatory {
            self.mandatory.insert(name.clone());
        } else {
            self.holes.insert(name.clone());
        }
        self.make(K::Var(name))
    }

    fn add_check(
        &mut self,
        path: &[usize],
        kind: RuntimeTypeCheckKind,
    ) -> Result<(), ExpressionTypeError> {
        self.step(path.len())?;
        self.account(size_of_val(path))?;
        if let RuntimeTypeCheckKind::Projection {
            step: PathStep::Field(name),
            ..
        }
        | RuntimeTypeCheckKind::SchemaProjection {
            step: PathStep::Field(name),
            ..
        } = &kind
        {
            self.account(name.len())?;
        }
        self.checks.try_reserve(1).map_err(allocation)?;
        self.checks.push(RuntimeTypeCheck {
            expression_path: path.to_vec(),
            kind,
        });
        Ok(())
    }

    fn constraint(
        &mut self,
        actual: &Port,
        expected: &Port,
        path: &[usize],
        callback: bool,
    ) -> Result<(), ExpressionTypeError> {
        self.step(path.len())?;
        self.account(size_of_val(path))?;
        let actual = self.copy_port(actual)?;
        let expected = self.copy_port(expected)?;
        self.constraints.try_reserve(1).map_err(allocation)?;
        self.constraints.push(Constraint {
            path: path.to_vec(),
            actual,
            expected,
            callback,
        });
        Ok(())
    }

    fn require(
        &mut self,
        actual: &Port,
        expected: T,
        path: &[usize],
    ) -> Result<(), ExpressionTypeError> {
        self.unify(&expected, actual.value_type(), 0)?;
        self.constraint(actual, &Port::new(expected, true), path, false)
    }

    fn instantiate(
        &mut self,
        signature: &FunctionSignature,
    ) -> Result<(Vec<Port>, Port), ExpressionTypeError> {
        let mut names = BTreeMap::new();
        for name in signature.type_parameters() {
            names.insert(name.clone(), self.fresh(true)?);
        }
        let params = signature
            .parameters()
            .iter()
            .map(|p| self.rename_port(p, &names, 0))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((params, self.rename_port(signature.returns(), &names, 0)?))
    }

    fn rename_port(
        &mut self,
        port: &Port,
        names: &BTreeMap<Identifier, T>,
        depth: usize,
    ) -> Result<Port, ExpressionTypeError> {
        Ok(Port::new(
            self.rename(port.value_type(), names, depth)?,
            port.required(),
        ))
    }

    fn rename(
        &mut self,
        ty: &T,
        names: &BTreeMap<Identifier, T>,
        depth: usize,
    ) -> Result<T, ExpressionTypeError> {
        self.step(depth)?;
        if let K::Var(name) = ty.kind() {
            return self.copy_type(
                names
                    .get(name)
                    .ok_or(ExpressionTypeError::UnresolvedGeneric)?,
            );
        }
        self.map_children(ty, depth, |s, t, d| s.rename(t, names, d))
    }

    fn map_children(
        &mut self,
        ty: &T,
        depth: usize,
        mut map: impl FnMut(&mut Self, &T, usize) -> Result<T, ExpressionTypeError>,
    ) -> Result<T, ExpressionTypeError> {
        let kind = match ty.kind() {
            K::List(t) => K::List(Box::new(map(self, t, depth + 1)?)),
            K::Map(t) => K::Map(Box::new(map(self, t, depth + 1)?)),
            K::Record(fields) => {
                let fields = fields
                    .iter()
                    .map(|(name, port)| {
                        self.map_port(port, depth, &mut map)
                            .map(|port| (name.clone(), port))
                    })
                    .collect::<Result<_, _>>()?;
                K::Record(fields)
            },
            K::Union(types) => {
                return types
                    .iter()
                    .map(|t| map(self, t, depth + 1))
                    .collect::<Result<_, _>>()
                    .and_then(|types| self.union(types));
            },
            K::Function { parameters, returns } => {
                return self.map_signature(parameters, returns, depth, map);
            },
            _ => return self.copy_type(ty),
        };
        self.make(kind)
    }

    fn map_signature(
        &mut self,
        parameters: &[Port],
        returns: &Port,
        depth: usize,
        mut map: impl FnMut(&mut Self, &T, usize) -> Result<T, ExpressionTypeError>,
    ) -> Result<T, ExpressionTypeError> {
        let parameters = parameters
            .iter()
            .map(|p| self.map_port(p, depth, &mut map))
            .collect::<Result<_, _>>()?;
        let returns = Box::new(self.map_port(returns, depth, &mut map)?);
        self.make(K::Function { parameters, returns })
    }

    fn map_port(
        &mut self,
        port: &Port,
        depth: usize,
        map: &mut impl FnMut(&mut Self, &T, usize) -> Result<T, ExpressionTypeError>,
    ) -> Result<Port, ExpressionTypeError> {
        Ok(Port::new(
            map(self, port.value_type(), depth + 1)?,
            port.required(),
        ))
    }

    fn deref(&mut self, ty: &T) -> Result<T, ExpressionTypeError> {
        let mut current = ty;
        while let K::Var(name) = current.kind() {
            let Some(next) = self.bindings.get(name) else {
                break;
            };
            self.work = self
                .work
                .checked_add(1)
                .ok_or(ExpressionTypeError::InferenceLimit)?;
            if self.work > self.limits.max_document_bytes {
                return Err(ExpressionTypeError::InferenceLimit);
            }
            current = next;
        }
        let size = self.sizes.measure(current, self.limits)?;
        self.bytes = self
            .bytes
            .checked_add(size)
            .ok_or(ExpressionTypeError::InferenceLimit)?;
        if self.bytes > self.limits.max_document_bytes {
            return Err(ExpressionTypeError::InferenceLimit);
        }
        Ok(current.clone())
    }

    fn substitute_port(&mut self, p: &Port, depth: usize) -> Result<Port, ExpressionTypeError> {
        Ok(Port::new(
            self.substitute(p.value_type(), depth)?,
            p.required(),
        ))
    }

    fn substitute(&mut self, ty: &T, depth: usize) -> Result<T, ExpressionTypeError> {
        self.step(depth)?;
        let ty = self.deref(ty)?;
        self.map_children(&ty, depth, |s, t, d| s.substitute(t, d))
    }

    fn occurs(
        &mut self,
        name: &Identifier,
        ty: &T,
        depth: usize,
    ) -> Result<bool, ExpressionTypeError> {
        self.step(depth)?;
        let ty = self.deref(ty)?;
        if matches!(ty.kind(), K::Var(n) if n == name) {
            return Ok(true);
        }
        for child in children(&ty) {
            if self.occurs(name, child, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn union(&mut self, types: Vec<T>) -> Result<T, ExpressionTypeError> {
        let mut unique = BTreeMap::new();
        let mut pending = types;
        while let Some(ty) = pending.pop() {
            self.step(0)?;
            if let K::Union(children) = ty.kind() {
                for t in children {
                    pending.push(self.copy_type(t)?);
                }
            } else {
                unique.insert(ty.encode(TypeContext::Signature, self.limits)?, ty);
            }
        }
        if unique.len() == 1 {
            return Ok(unique.into_values().next().expect("one member"));
        }
        self.make(K::Union(unique.into_values().collect()))
    }

    fn schema_path(
        &mut self,
        schema: Digest,
        steps: &[PathStep],
        path: &[usize],
    ) -> Result<Port, ExpressionTypeError> {
        self.step(path.len())?;
        let port = self.schema_hint(schema, steps)?;
        self.charge_type(port.value_type())?;
        self.add_check(
            path,
            RuntimeTypeCheckKind::SchemaProjection {
                schema,
                step: steps[0].clone(),
            },
        )?;
        Ok(port)
    }

    fn schema_hint(
        &mut self,
        schema: Digest,
        steps: &[PathStep],
    ) -> Result<Port, ExpressionTypeError> {
        let mut limits = self.limits.clone();
        limits.max_document_bytes = limits.max_document_bytes.saturating_sub(self.bytes);
        let (port, work) = self
            .schemas
            .expect("schema-aware analysis")
            .projection_hint(&schema, steps, &limits)
            .map_err(|e| ExpressionTypeError::Schema(Box::new(e)))?;
        self.account(work)?;
        Ok(port)
    }

    fn refined_families(&mut self, ty: &T) -> Result<u16, ExpressionTypeError> {
        self.step(0)?;
        if let K::Union(members) = ty.kind() {
            let mut result = 0;
            for member in members {
                result |= self.refined_families(member)?;
            }
            return Ok(result);
        }
        if let K::Schema(id) = ty.kind()
            && self.schemas.is_some()
        {
            return Ok(families(self.schema_hint(*id, &[])?.value_type()));
        }
        Ok(families(ty))
    }

    fn builtin_record(&mut self, builtin: P) -> Result<T, ExpressionTypeError> {
        self.step(0)?;
        let ty = crate::builtin_record_type(builtin, self.limits)?
            .ok_or(ExpressionTypeError::InvalidProjection)?;
        self.charge_type(&ty)?;
        Ok(ty)
    }
}

fn alternatives(ty: &T) -> &[T] {
    match ty.kind() {
        K::Union(types) => types,
        _ => std::slice::from_ref(ty),
    }
}

fn children(ty: &T) -> Vec<&T> {
    match ty.kind() {
        K::List(t) | K::Map(t) => vec![t],
        K::Record(f) => f.iter().map(|(_, p)| p.value_type()).collect(),
        K::Union(v) => v.iter().collect(),
        K::Function { parameters, returns } => parameters
            .iter()
            .map(Port::value_type)
            .chain(std::iter::once(returns.value_type()))
            .collect(),
        _ => vec![],
    }
}

fn has_variable(ty: &T) -> bool {
    matches!(ty.kind(), K::Var(_)) || children(ty).into_iter().any(has_variable)
}

const NULL: u16 = 1;
const BOOL: u16 = 2;
const INT: u16 = 4;
const FLOAT: u16 = 8;
const TEXT: u16 = 16;
const BYTES: u16 = 32;
const ARRAY: u16 = 64;
const OBJECT: u16 = 128;
const JSON: u16 = NULL | BOOL | INT | FLOAT | TEXT | ARRAY | OBJECT;

fn families(ty: &T) -> u16 {
    match ty.kind() {
        K::Builtin(p) => builtin_family(*p),
        K::Enum(_) => TEXT,
        K::Schema(_) => JSON,
        K::List(_) => ARRAY,
        K::Map(_) | K::Record(_) => OBJECT,
        K::Union(types) => types.iter().fold(0, |mask, t| mask | families(t)),
        K::Var(_) => u16::MAX,
        K::Function { .. } => 256,
    }
}

fn builtin_family(p: P) -> u16 {
    match p {
        P::Null => NULL,
        P::Boolean => BOOL,
        P::Integer => INT,
        P::Float => FLOAT,
        P::String => TEXT,
        P::Bytes => BYTES,
        P::Json => JSON,
        _ => OBJECT,
    }
}

fn comparison(op: B, a: u16, b: u16) -> Match {
    let equality = matches!(op, B::Eq | B::Ne);
    if equality && (a == NULL && b & NULL != 0 || b == NULL && a & NULL != 0) {
        return Match::Yes;
    }
    let allowed = if equality {
        NULL | BOOL | INT | FLOAT | TEXT
    } else {
        INT | FLOAT | TEXT
    };
    let common = a & b & allowed;
    if common == 0 {
        Match::Never
    } else if a == b && a.count_ones() == 1 {
        Match::Yes
    } else {
        Match::Runtime
    }
}

fn length_match(ty: &T) -> Match {
    match ty.kind() {
        K::Builtin(
            P::String
            | P::Bytes
            | P::Regex
            | P::Error
            | P::McpResourceResult
            | P::McpPromptResult
            | P::McpToolResult,
        )
        | K::Enum(_)
        | K::List(_)
        | K::Map(_)
        | K::Record(_) => Match::Yes,
        K::Builtin(P::Json) | K::Schema(_) | K::Var(_) => Match::Runtime,
        K::Union(types) => {
            let results: Vec<_> = types.iter().map(length_match).collect();
            if results.iter().all(|r| *r == Match::Yes) {
                Match::Yes
            } else if results.iter().all(|r| *r == Match::Never) {
                Match::Never
            } else {
                Match::Runtime
            }
        },
        _ => Match::Never,
    }
}

fn allocation(_: std::collections::TryReserveError) -> ExpressionTypeError {
    ExpressionTypeError::AllocationFailed
}

/// Static, input-free expression typing failures.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExpressionTypeError {
    /// Literal regex syntax or compiler ceiling failure.
    Regex(crate::RegexError),
    /// Location-preserving native schema refinement admission failed.
    Schema(Box<crate::NativeSchemaError>),
    /// Codec failure.
    Codec(htlk_cbor::Error),
    /// Expression representation/context failure.
    Expression(crate::ExpressionError),
    /// Type construction failure.
    Type(crate::TypeError),
    /// Manifest validation failure.
    Metadata(crate::MetadataError),
    /// A supplied manifest/template key disagrees with its identity.
    IdentityMismatch,
    /// Referenced root is not declared in this environment.
    UnknownReference,
    /// Referenced child outcome is not declared.
    UnknownOutcome,
    /// Referenced library is absent.
    UnknownLibrary,
    /// Referenced function is absent.
    UnknownFunction,
    /// Referenced template is absent.
    UnknownTemplate,
    /// Positional count or named render coverage differs.
    Arity,
    /// Actual and expected types are statically incompatible.
    TypeMismatch,
    /// Operator cannot accept these static operand representations.
    OperandType,
    /// No union variant declares/supports the requested projection.
    InvalidProjection,
    /// A static callable appears outside a declared function argument position.
    CallableAsValue,
    /// Callback type or presence variance is incompatible.
    CallbackMismatch,
    /// Generic union constraints do not select a unique inference path.
    AmbiguousGeneric,
    /// A declared call-site variable remains unresolved.
    UnresolvedGeneric,
    /// Unification would create an infinite type.
    RecursiveGeneric,
    /// Type analysis work or derived storage exceeds its allowance.
    InferenceLimit,
    /// Environment/type depth or encoding limit exceeded.
    LimitExceeded {
        /// Exhausted resource.
        limit: LimitKind,
        /// Configured ceiling.
        maximum: usize,
    },
    /// A storage reservation failed.
    AllocationFailed,
}

macro_rules! from_error {
    ($t:ty, $v:ident) => {
        impl From<$t> for ExpressionTypeError {
            fn from(e: $t) -> Self {
                Self::$v(e)
            }
        }
    };
}
from_error!(htlk_cbor::Error, Codec);
from_error!(crate::ExpressionError, Expression);
from_error!(crate::TypeError, Type);
from_error!(crate::MetadataError, Metadata);

impl fmt::Display for ExpressionTypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "expression type error: {self:?}")
    }
}

impl std::error::Error for ExpressionTypeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Regex(e) => Some(e),
            Self::Schema(e) => Some(e.as_ref()),
            Self::Codec(e) => Some(e),
            Self::Expression(e) => Some(e),
            Self::Type(e) => Some(e),
            Self::Metadata(e) => Some(e),
            _ => None,
        }
    }
}

impl ExpressionTypeError {
    /// Specification diagnostic family for this expression admission failure.
    pub fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::Regex(_) => "C_REGEX",
            Self::Schema(_) => "C_SCHEMA",
            Self::UnknownReference | Self::UnknownOutcome => "C_NAME",
            Self::UnknownLibrary
            | Self::UnknownFunction
            | Self::Metadata(_)
            | Self::IdentityMismatch => "C_LIBRARY",
            Self::UnknownTemplate => "C_PROMPT",
            Self::Expression(_) => "C_SCOPE",
            Self::Codec(_)
            | Self::LimitExceeded { .. }
            | Self::AllocationFailed
            | Self::InferenceLimit => "C_SERIALIZATION",
            _ => "C_TYPE",
        }
    }
}
