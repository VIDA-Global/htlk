//! Static admission connected to actual-value expression enforcement.
mod callback;
use crate::{
    EvaluationArgument, EvaluationContext, EvaluationError as Error, EvaluationMeter,
    EvaluationOutcome, EvaluationResult, EvaluationValue as V, EvaluatorLimits, Expression,
    ExpressionAnalysis, ExpressionContext, ExpressionTypeEnvironment, Identifier, NativeSchemas,
    PathStep, Port, PromptTemplate, RuntimeTypeCheckKind as Check, ValueReference, digest::Digest,
};
pub use callback::{CallbackArgument, CallbackInvocation};
use htlk_cbor::{Limits, Value};
use htlk_executable::cbor as htlk_cbor;
use std::borrow::Cow;
use std::{cell::RefCell, collections::BTreeMap};

/// A statically admitted expression with enforced actual-value constraints.
/// Borrows immutable syntax/declarations and rejects unresolved schema projections.
/// Native function and callback execution still require a trusted linked context;
/// this adapter is not whole-graph admission or a native function registry.
pub struct CheckedExpression<'a> {
    expression: &'a Expression,
    context: ExpressionContext,
    pub(crate) environment: &'a ExpressionTypeEnvironment,
    analysis: Cow<'a, ExpressionAnalysis>,
    limits: Limits,
    pub(crate) schemas: Option<&'a NativeSchemas>,
}
impl<'a> CheckedExpression<'a> {
    /// Analyzes all branches and prepares node-local runtime enforcement.
    ///
    /// # Errors
    /// Returns static typing errors, limits, or unresolved schema projections.
    pub fn new(
        expression: &'a Expression,
        context: ExpressionContext,
        environment: &'a ExpressionTypeEnvironment,
        expected: Option<&Port>,
        limits: &Limits,
    ) -> Result<Self, Error> {
        Self::prepare(expression, context, environment, expected, None, limits)
    }
    /// Admits schema projections against immutable offline validators. The admitted
    /// validators remain pinned for evaluation, including native callback checks.
    ///
    /// # Errors
    /// Returns static typing, missing prescribed schema roots, or resource errors.
    pub fn with_schemas(
        expression: &'a Expression,
        context: ExpressionContext,
        environment: &'a ExpressionTypeEnvironment,
        expected: Option<&Port>,
        schemas: &'a NativeSchemas,
        limits: &Limits,
    ) -> Result<Self, Error> {
        Self::prepare(
            expression,
            context,
            environment,
            expected,
            Some(schemas),
            limits,
        )
    }
    fn prepare(
        expression: &'a Expression,
        context: ExpressionContext,
        environment: &'a ExpressionTypeEnvironment,
        expected: Option<&Port>,
        schemas: Option<&'a NativeSchemas>,
        limits: &Limits,
    ) -> Result<Self, Error> {
        let analysis = match schemas {
            Some(schemas) => crate::check_expression_with_schemas(
                expression,
                context,
                environment,
                expected,
                schemas,
                limits,
            )?,
            None => crate::check_expression(expression, context, environment, expected, limits)?,
        };
        for check in analysis.runtime_checks() {
            if let Check::SchemaProjection { schema, .. } = check.kind
                && !schemas.is_some_and(|schemas| schemas.has_schema_type(&schema))
            {
                return Err(Error::UnresolvedType);
            }
        }
        Ok(Self {
            expression,
            context,
            environment,
            analysis: Cow::Owned(analysis),
            limits: limits.clone(),
            schemas,
        })
    }
    pub(crate) fn borrow_admitted(
        expression: &'a Expression,
        context: ExpressionContext,
        environment: &'a ExpressionTypeEnvironment,
        analysis: &'a ExpressionAnalysis,
        schemas: &'a NativeSchemas,
        limits: &Limits,
    ) -> Self {
        Self {
            expression,
            context,
            environment,
            analysis: Cow::Borrowed(analysis),
            schemas: Some(schemas),
            limits: limits.clone(),
        }
    }
    /// The complete static analysis used by this adapter.
    pub fn analysis(&self) -> &ExpressionAnalysis {
        &self.analysis
    }
    /// Evaluates lazily, validating every evaluated result and reference root.
    /// Schema checks use the supplied offline native validators.
    ///
    /// # Errors
    /// Returns evaluation, actual-value type, schema, projection, or limit errors.
    pub fn evaluate(
        &self,
        context: &impl EvaluationContext,
        schemas: Option<&NativeSchemas>,
        policy: &EvaluatorLimits,
    ) -> Result<EvaluationResult, Error> {
        crate::evaluate::evaluate_admitted(
            self.expression,
            &CheckedContext {
                plan: self,
                inner: context,
                schemas: self.schemas.or(schemas),
                trace: RefCell::new(SchemaTrace::default()),
            },
            &self.limits,
            policy,
        )
    }
    /// Context admitted during construction; evaluation cannot change it.
    pub fn context(&self) -> ExpressionContext {
        self.context
    }
}
fn lookup_work(meter: &mut EvaluationMeter<'_>, count: usize, extra: usize) -> Result<(), Error> {
    let levels = u64::from((usize::BITS - count.leading_zeros()).max(1));
    meter.charge(
        (meter
            .expression_path()
            .len()
            .saturating_add(extra)
            .saturating_add(1) as u64)
            .saturating_mul(levels),
    )
}
struct CheckedContext<'a, 'b, C> {
    plan: &'a CheckedExpression<'b>,
    inner: &'a C,
    schemas: Option<&'a NativeSchemas>,
    trace: RefCell<SchemaTrace>,
}
#[derive(Default)]
struct SchemaTrace {
    values: BTreeMap<Vec<usize>, (crate::ValueType, Value)>,
    bytes: usize,
}
impl<C: EvaluationContext> CheckedContext<'_, '_, C> {
    fn retain_schema_root(
        &self,
        expression: &Expression,
        node: &crate::ExpressionNodeType,
        value: &V,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<(), Error> {
        use crate::{ExpressionKind as E, ValueTypeKind as K};
        if !self
            .plan
            .analysis
            .retains_schema_root(meter.expression_path())
        {
            return Ok(());
        }
        if matches!(expression.kind(), E::Ref { .. }) {
            return Ok(());
        }
        let ty = node.port.value_type();
        let root = matches!(ty.kind(), K::Schema(_))
            || matches!(ty.kind(),K::Union(members) if members.iter().any(|member|matches!(member.kind(),K::Schema(_))));
        if !root {
            return Ok(());
        }
        let V::Present(value) = value else {
            return Ok(());
        };
        let size = meter.inspect(value)?;
        let metadata = ty
            .encode(crate::TypeContext::Value, meter.program_limits())?
            .len()
            .saturating_add(size_of_val(meter.expression_path()));
        meter.charge(metadata as u64)?;
        let mut trace = self.trace.borrow_mut();
        let bytes = trace
            .bytes
            .checked_add(size)
            .and_then(|n| n.checked_add(metadata))
            .ok_or(Error::Limit("schema provenance"))?;
        if bytes > meter.program_limits().max_document_bytes {
            return Err(Error::Limit("schema provenance"));
        }
        trace.values.insert(
            meter.expression_path().to_vec(),
            (ty.clone(), value.clone()),
        );
        trace.bytes = bytes;
        Ok(())
    }
    fn schema_origin(
        &self,
        expression: &Expression,
        position: &mut Vec<usize>,
        path: &[PathStep],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<Option<V>, Error> {
        meter.charge(
            (position.len().saturating_add(1) as u64).saturating_mul(u64::from(
                (usize::BITS - self.plan.analysis.nodes().len().leading_zeros()).max(1),
            )),
        )?;
        let index = self
            .plan
            .analysis
            .nodes()
            .binary_search_by(|node| node.expression_path.cmp(position))
            .map_err(|_| Error::UnresolvedType)?;
        if !self.plan.analysis.nodes()[index].schema_derived {
            return Ok(None);
        }
        if let Some((ty, value)) = self.trace.borrow().values.get(position.as_slice()) {
            return crate::runtime_type::project(value, ty, path, self.schemas, meter).map(Some);
        }

        self.project_origin(expression, position, path, meter)
    }
    fn project_origin(
        &self,
        expression: &Expression,
        position: &mut Vec<usize>,
        path: &[PathStep],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<Option<V>, Error> {
        use crate::ExpressionKind as E;
        match expression.kind() {
            E::Ref {
                source,
                path: prefix,
            } => {
                let path = joined_path(prefix, path, meter)?;
                self.resolve(source, &path, meter).map(Some)
            }
            E::Get {
                value,
                path: prefix,
            } => {
                let path = joined_path(prefix, path, meter)?;
                position.push(0);
                let result = self.schema_origin(value, position, &path, meter);
                position.pop();
                result
            }
            E::Record(fields) => self.record_origin(fields, position, path, meter),
            E::List(items) => {
                let Some((PathStep::Index(index), rest)) = path.split_first() else {
                    return Ok(None);
                };
                let Some((index, value)) = usize::try_from(*index)
                    .ok()
                    .and_then(|i| items.get(i).map(|value| (i, value)))
                else {
                    return Ok(None);
                };
                position.push(index);
                let result = self.schema_origin(value, position, rest, meter);
                position.pop();
                result
            }
            _ => Ok(None),
        }
    }
    fn record_origin(
        &self,
        fields: &[(String, Expression)],
        position: &mut Vec<usize>,
        path: &[PathStep],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<Option<V>, Error> {
        let Some((PathStep::Field(name), rest)) = path.split_first() else {
            return Ok(None);
        };
        meter.charge((name.len() as u64).saturating_mul(u64::from(
            (usize::BITS - fields.len().leading_zeros()).max(1),
        )))?;
        let Ok(index) = fields.binary_search_by(|(key, _)| key.cmp(name)) else {
            return Ok(None);
        };
        position.push(index);
        let result = self.schema_origin(&fields[index].1, position, rest, meter);
        position.pop();
        result
    }
    fn check_port(
        &self,
        node: &crate::ExpressionNodeType,
        value: &V,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<(), Error> {
        if !node.callable {
            port(value, &node.port, self.schemas, meter)?;
        }
        if node.expression_path.is_empty()
            && let Some(boundary) = self.plan.analysis.boundary()
        {
            port(value, boundary, self.schemas, meter)?;
        }
        Ok(())
    }
    fn check_runtime(&self, value: &V, meter: &mut EvaluationMeter<'_>) -> Result<(), Error> {
        lookup_work(meter, self.plan.analysis.runtime_checks().len(), 0)?;
        for check in self.plan.analysis.checks_at(meter.expression_path()) {
            meter.charge(1)?;
            match &check.kind {
                Check::Present if matches!(value, V::Absent) => {
                    return Err(Error::AbsentOperand);
                }
                Check::Value(expected) => port(value, expected, self.schemas, meter)?,
                Check::SchemaProjection { schema, .. }
                    if !self
                        .schemas
                        .is_some_and(|schemas| schemas.has_schema_type(schema)) =>
                {
                    return Err(Error::UnresolvedType);
                }
                // Operators enforce comparison/length; projections use the
                // declared source types through resolve/project below.
                _ => (),
            }
        }
        Ok(())
    }
    fn check_arguments(
        &self,
        boundary: &crate::ExpressionCallType,
        arguments: &[EvaluationArgument],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<(), Error> {
        for (argument, expected) in arguments.iter().zip(&boundary.parameters) {
            meter.visit(1)?;
            match (argument, expected.value_type().kind()) {
                (EvaluationArgument::Function { .. }, crate::ValueTypeKind::Function { .. }) => (),
                (EvaluationArgument::Value(V::Pending), _) => return Err(Error::OperandType),
                (EvaluationArgument::Value(value), _) => {
                    port(value, expected, self.schemas, meter)?
                }
                _ => return Err(Error::CallableAsValue),
            }
        }
        Ok(())
    }
    fn boundary(
        &self,
        library: Digest,
        name: &Identifier,
        count: usize,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<&crate::ExpressionCallType, Error> {
        lookup_work(meter, self.plan.analysis.calls().len(), 0)?;
        let index = self
            .plan
            .analysis
            .calls()
            .binary_search_by(|call| call.expression_path.as_slice().cmp(meter.expression_path()))
            .map_err(|_| Error::UnresolvedType)?;
        let boundary = &self.plan.analysis.calls()[index];
        if boundary.library != library
            || &boundary.name != name
            || boundary.parameters.len() != count
        {
            return Err(Error::UnresolvedType);
        }
        Ok(boundary)
    }
}
fn joined_path(
    first: &[PathStep],
    second: &[PathStep],
    meter: &mut EvaluationMeter<'_>,
) -> Result<Vec<PathStep>, Error> {
    let count = first
        .len()
        .checked_add(second.len())
        .ok_or(Error::Limit("schema projection path"))?;
    meter.visit(count as u64)?;
    let mut size = count.saturating_mul(size_of::<PathStep>());
    for step in first.iter().chain(second) {
        if let PathStep::Field(name) = step {
            size = size
                .checked_add(name.len())
                .ok_or(Error::Limit("schema projection path"))?;
        }
    }
    if size > meter.program_limits().max_document_bytes {
        return Err(Error::Limit("schema projection path"));
    }
    meter.charge(size as u64)?;
    let mut path = Vec::new();
    path.try_reserve_exact(count)
        .map_err(|_| Error::AllocationFailed)?;
    path.extend_from_slice(first);
    path.extend_from_slice(second);
    Ok(path)
}
fn port(
    value: &V,
    port: &Port,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<(), Error> {
    match value {
        V::Present(value) => crate::runtime_type::require(value, port.value_type(), schemas, meter),
        V::Absent if port.required() => Err(Error::AbsentOperand),
        _ => Ok(()),
    }
}
impl<C: EvaluationContext> EvaluationContext for CheckedContext<'_, '_, C> {
    fn check_result(
        &self,
        expression: &Expression,
        value: &V,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<(), Error> {
        self.inner.check_result(expression, value, meter)?;
        lookup_work(meter, self.plan.analysis.nodes().len(), 0)?;
        let index = self
            .plan
            .analysis
            .nodes()
            .binary_search_by(|node| node.expression_path.as_slice().cmp(meter.expression_path()))
            .map_err(|_| Error::UnresolvedType)?;
        let node = &self.plan.analysis.nodes()[index];

        self.check_port(node, value, meter)?;
        self.check_runtime(value, meter)?;
        if self
            .plan
            .analysis
            .retains_schema_root(meter.expression_path())
        {
            self.retain_schema_root(expression, node, value, meter)?;
        }
        Ok(())
    }
    fn resolve(
        &self,
        reference: &ValueReference,
        path: &[PathStep],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Error> {
        let declared = self
            .plan
            .environment
            .references
            .get(reference)
            .ok_or(Error::UnknownReference)?;
        let value = if path.is_empty() {
            self.inner.resolve(reference, &[], meter)?
        } else {
            meter.intermediate(|meter| self.inner.resolve(reference, &[], meter))?
        };
        port(&value, declared, self.schemas, meter)?;
        if path.is_empty() {
            return Ok(value);
        }
        match value {
            V::Present(value) => crate::runtime_type::project(
                &value,
                declared.value_type(),
                path,
                self.schemas,
                meter,
            ),
            V::Absent => Err(Error::AbsentOperand),
            V::Pending => Ok(V::Pending),
        }
    }
    fn project(
        &self,
        origin: &Expression,
        value: &Value,
        path: &[PathStep],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Error> {
        lookup_work(meter, self.plan.analysis.nodes().len(), 1)?;
        let mut child = meter.expression_path().to_vec();
        child.push(0);
        if let Some(result) = self.schema_origin(origin, &mut child, path, meter)? {
            return Ok(result);
        }
        let index = self
            .plan
            .analysis
            .nodes()
            .binary_search_by(|node| node.expression_path.cmp(&child))
            .map_err(|_| Error::UnresolvedType)?;
        crate::runtime_type::project(
            value,
            self.plan.analysis.nodes()[index].port.value_type(),
            path,
            self.schemas,
            meter,
        )
    }
    fn outcome(&self, node: &Identifier) -> Option<&EvaluationOutcome> {
        self.inner.outcome(node)
    }
    fn template(&self, digest: &Digest) -> Option<&PromptTemplate> {
        self.plan.environment.templates.get(digest)
    }
    fn call_at(
        &self,
        expression: &Expression,
        library: Digest,
        name: &Identifier,
        arguments: &[EvaluationArgument],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Error> {
        let boundary = self.boundary(library, name, arguments.len(), meter)?;
        self.check_arguments(boundary, arguments, meter)?;
        let value = self
            .inner
            .call_typed(expression, boundary, arguments, meter)?;
        if matches!(value, V::Pending) {
            return Err(Error::OperandType);
        }
        port(&value, &boundary.returns, self.schemas, meter)?;
        Ok(value)
    }
}
