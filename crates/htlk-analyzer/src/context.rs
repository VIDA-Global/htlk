//! Local name membership and use-context legality, independent of wire syntax.
use htlk_executable::*;
use std::collections::BTreeMap;

/// Checks contextual reference/outcome availability without resolving declarations
/// or inferring types. Useful for runtime's lower-level evaluator integration.
///
/// # Errors
/// Returns bounded representation failures or a located forbidden-reference error.
pub fn check_expression_context(
    expression: &Expression,
    context: ExpressionContext,
    limits: &cbor::Limits,
) -> Result<(), crate::ExpressionDiagnostic> {
    expression
        .to_value(limits)
        .map_err(|e| crate::ExpressionDiagnostic {
            expression_path: vec![],
            error: e.into(),
        })?;
    fn walk(
        e: &Expression,
        c: ExpressionContext,
        path: &mut Vec<usize>,
    ) -> Result<(), crate::ExpressionDiagnostic> {
        let result = match e.kind() {
            ExpressionKind::Ref { source, .. } => reference(source, c),
            ExpressionKind::Status(_) | ExpressionKind::Error(_) => outcome(c),
            _ => Ok(()),
        };
        result.map_err(|e| crate::ExpressionDiagnostic {
            expression_path: path.clone(),
            error: e.into(),
        })?;
        let mut child = |index, e: &Expression| {
            path.try_reserve(1)
                .map_err(|_| crate::ExpressionDiagnostic {
                    expression_path: path.clone(),
                    error: crate::ExpressionTypeError::AllocationFailed,
                })?;
            path.push(index);
            let result = walk(e, c, path);
            path.pop();
            result
        };
        for (index, expression) in e.children().enumerate() {
            child(index, expression)?;
        }
        Ok(())
    }
    walk(expression, context, &mut Vec::new())
}

pub(crate) fn scope(scope: &Scope, c: ScopeContext) -> Result<(), GraphRecordError> {
    scope_at(scope, c, "", &mut None)
}
pub(crate) fn scope_at(
    scope: &Scope,
    c: ScopeContext,
    base: &str,
    path: &mut Option<String>,
) -> Result<(), GraphRecordError> {
    *path = Some(base.to_owned());
    let f = scope.fields();

    check_role(f, c)?;
    let nodes: BTreeMap<_, _> = f
        .nodes
        .iter()
        .map(|n| (n.id().as_str(), n.fields()))
        .collect();

    check_initializers(f, base, path)?;
    for (index, edge) in f.edges.iter().enumerate() {
        *path = Some(format!("{base}/edges/{index}/source"));

        source(edge.source(), f, c, &nodes)?;
        *path = Some(format!("{base}/edges/{index}/destination"));

        destination(edge.destination(), f, c, &nodes)?;
    }
    Ok(())
}
fn check_role(f: &ScopeFields, c: ScopeContext) -> Result<(), GraphRecordError> {
    if c == ScopeContext::Ordinary && !f.carried.is_empty() {
        return Err(GraphRecordError::InvalidScopeRole);
    }
    if c == ScopeContext::LoopBody
        && (f.limits != ExecutionLimits::new()
            || !truth(&f.preconditions)
            || !truth(&f.postconditions))
    {
        return Err(GraphRecordError::InvalidScopeRole);
    }
    Ok(())
}
fn check_initializers(
    f: &ScopeFields,
    base: &str,
    path: &mut Option<String>,
) -> Result<(), GraphRecordError> {
    for (index, node) in f.nodes.iter().enumerate() {
        *path = Some(format!("{base}/nodes/{index}/operation"));
        let n = node.fields();
        if let Operation::Loop { initializers, .. } = &n.operation {
            for (_, input) in initializers {
                require_port(&n.inputs, input, "loop initializer input")?;
            }
        }
    }
    Ok(())
}
fn source(
    endpoint: &EdgeSource,
    f: &ScopeFields,
    c: ScopeContext,
    nodes: &BTreeMap<&str, &NodeFields>,
) -> Result<(), GraphRecordError> {
    match endpoint {
        EdgeSource::Input(n) => require_port(&f.inputs, n, "scope input")?,
        EdgeSource::Carried(n) => {
            if c != ScopeContext::LoopBody {
                return Err(GraphRecordError::InvalidScopeRole);
            }
            require_port(&f.carried, n, "carried source")?;
        }
        EdgeSource::Output { node, port } => require_port(
            &nodes
                .get(node.as_str())
                .ok_or(GraphRecordError::UnknownEndpoint("source node"))?
                .outputs,
            port,
            "source output",
        )?,
    }
    Ok(())
}
fn destination(
    endpoint: &EdgeDestination,
    f: &ScopeFields,
    c: ScopeContext,
    nodes: &BTreeMap<&str, &NodeFields>,
) -> Result<(), GraphRecordError> {
    match endpoint {
        EdgeDestination::Output(n) => require_port(&f.outputs, n, "scope output")?,
        EdgeDestination::Next(n) => {
            if c != ScopeContext::LoopBody {
                return Err(GraphRecordError::InvalidScopeRole);
            }
            require_port(&f.carried, n, "next destination")?;
        }
        EdgeDestination::Input { node, port } => require_port(
            &nodes
                .get(node.as_str())
                .ok_or(GraphRecordError::UnknownEndpoint("destination node"))?
                .inputs,
            port,
            "destination input",
        )?,
    }
    Ok(())
}
fn truth(e: &Expression) -> bool {
    matches!(
        e.kind(),
        ExpressionKind::Literal(ScalarLiteral::Boolean(true))
    )
}
fn require_port(
    table: &PortTable,
    name: &Identifier,
    site: &'static str,
) -> Result<(), GraphRecordError> {
    if table.get(name.as_str()).is_some() {
        Ok(())
    } else {
        Err(GraphRecordError::UnknownEndpoint(site))
    }
}

pub(crate) fn reference(r: &ValueReference, c: ExpressionContext) -> Result<(), ExpressionError> {
    use ExpressionContext as C;
    let (allowed, label) = match r {
        ValueReference::Input(_) => (true, "input"),
        ValueReference::Output { .. } => (matches!(c, C::Guard { .. } | C::LoopUntil), "output"),
        ValueReference::ScopeOutput(_) => (
            matches!(
                c,
                C::PrimitivePostconditions
                    | C::ScopePostconditions
                    | C::WrapperPostconditions
                    | C::LoopUntil
                    | C::LoopPostconditions
            ),
            "scope_output",
        ),
        ValueReference::Carried(_) => (
            matches!(c, C::Guard { loop_body: true } | C::LoopUntil),
            "carried",
        ),
        ValueReference::Next(_) => (matches!(c, C::LoopUntil), "next"),
    };
    if allowed {
        Ok(())
    } else {
        Err(ExpressionError::ForbiddenReference(label))
    }
}
pub(crate) fn outcome(c: ExpressionContext) -> Result<(), ExpressionError> {
    if matches!(
        c,
        ExpressionContext::Guard { .. }
            | ExpressionContext::ScopePostconditions
            | ExpressionContext::LoopUntil
    ) {
        Ok(())
    } else {
        Err(ExpressionError::ForbiddenReference("node outcome"))
    }
}

/// Checks bounded signature representation and resolves its declared variables.
///
/// # Errors
/// Returns metadata limits or an undeclared generic variable.
pub fn check_function_signature(
    value: &FunctionSignature,
    limits: &cbor::Limits,
) -> Result<(), MetadataError> {
    value.to_value(limits)?;
    signature(value)
}

/// Checks bounded template representation and exact slot/parameter name coverage.
///
/// # Errors
/// Returns representation limits, allocation failures or a parameter mismatch.
pub fn check_prompt_template(
    value: &PromptTemplate,
    limits: &cbor::Limits,
) -> Result<(), ExpressionError> {
    value.to_value(limits)?;
    template(value)
}
pub(crate) fn template(value: &PromptTemplate) -> Result<(), ExpressionError> {
    let mut slots = Vec::new();
    for part in value.parts() {
        if let TemplatePart::Slot(name) = part {
            slots
                .try_reserve(1)
                .map_err(|_| ExpressionError::AllocationFailed)?;
            slots.push(name);
        }
    }
    slots.sort_unstable();
    slots.dedup();
    if slots.len() != value.parameters().len()
        || slots
            .iter()
            .zip(value.parameters())
            .any(|(slot, (name, _))| *slot != name)
    {
        return Err(ExpressionError::TemplateParameterMismatch);
    }
    Ok(())
}

pub(crate) fn signature(signature: &FunctionSignature) -> Result<(), MetadataError> {
    for port in signature
        .parameters()
        .iter()
        .chain(std::iter::once(signature.returns()))
    {
        visit_type(port.value_type(), &|kind| {
            if let ValueTypeKind::Var(name) = kind
                && !signature.type_parameters().contains(name)
            {
                return Err(MetadataError::UndeclaredTypeVariable);
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Visit nested types in declaration order without copying their members.
pub(crate) fn visit_type<E>(
    ty: &ValueType,
    check: &impl Fn(&ValueTypeKind) -> Result<(), E>,
) -> Result<(), E> {
    use ValueTypeKind as K;
    check(ty.kind())?;
    let visit_port = |port: &Port| visit_type(port.value_type(), check);
    match ty.kind() {
        K::List(child) | K::Map(child) => visit_type(child, check),
        K::Record(fields) => fields.iter().try_for_each(|(_, p)| visit_port(p)),
        K::Union(types) => types.iter().try_for_each(|t| visit_type(t, check)),
        K::Function {
            parameters,
            returns,
        } => parameters
            .iter()
            .chain(std::iter::once(returns.as_ref()))
            .try_for_each(visit_port),
        _ => Ok(()),
    }
}
