//! Canonical observation paths, protected contract failures and binding records.
use super::*;

pub(in crate::execution) struct DiagnosticSite<'a> {
    pub scope: &'a ScopeState,
    pub node: Option<&'a Node>,
    pub site: &'a str,
    pub revision: i64,
}

pub(in crate::execution) fn condition_error(
    result: &crate::influence::InfluencedEvaluation,
    false_code: FailureCode,
) -> Option<RuntimeFailure> {
    match &result.result {
        Err(e) => Some(RuntimeFailure::new(e.code())),
        Ok(value) => match value.value {
            EvaluationValue::Present(Value::Bool(true)) => None,
            EvaluationValue::Present(Value::Bool(false)) => Some(RuntimeFailure::new(false_code)),
            EvaluationValue::Pending => Some(RuntimeFailure::new(FailureCode::Invariant)),
            _ => Some(RuntimeFailure::new(FailureCode::Expression)),
        },
    }
}

pub(in crate::execution) fn contract_diagnostic(
    runtime: &Runtime,
    location: DiagnosticSite<'_>,
    error: &RuntimeFailure,
    influence: &SecurityLabels,
) -> Result<RecordWrite, RuntimeError> {
    let DiagnosticSite {
        scope,
        node,
        site,
        revision,
    } = location;
    let definition = digest(&scope.record.payload, "definition_digest")?;
    let (owner, path) = if let Some(node) = node {
        let index = scope
            .definition
            .fields()
            .nodes
            .iter()
            .position(|n| n.id() == node.id())
            .ok_or_else(err)?;
        (
            InvocationId::new(scope.id, node.id(), &runtime.config.limits)
                .map_err(RuntimeError::invariant)?
                .to_string(),
            format!("/scopes/{definition}/nodes/{index}/{site}"),
        )
    } else if site == "until" {
        let ScopeUse::Node { scope: owner, node } = &scope.site else {
            return Err(err());
        };
        let nodes = &scope.executable.document().fields().scopes[owner]
            .fields()
            .nodes;
        let index = nodes.iter().position(|n| n.id() == node).ok_or_else(err)?;
        (
            scope.id.to_string(),
            format!("/scopes/{owner}/nodes/{index}/operation/3"),
        )
    } else {
        (scope.id.to_string(), format!("/scopes/{definition}/{site}"))
    };
    diagnostic(
        runtime,
        location,
        format!("{owner}:{revision}:{site}"),
        path,
        error,
        influence,
    )
}

pub(in crate::execution) fn validation_diagnostics(
    runtime: &Runtime,
    scope: &ScopeState,
    node: Option<&Node>,
    boundary: &str,
    errors: &[(Identifier, RuntimeFailure)],
    influence: &SecurityLabels,
) -> Result<Vec<RecordWrite>, RuntimeError> {
    errors
        .iter()
        .map(|(port, error)| {
            contract_diagnostic(
                runtime,
                DiagnosticSite {
                    scope,
                    node,
                    site: &format!("{boundary}/{port}"),
                    revision: scope.record.revision,
                },
                error,
                influence,
            )
        })
        .collect()
}

fn diagnostic(
    runtime: &Runtime,
    location: DiagnosticSite<'_>,
    id: String,
    path: String,
    error: &RuntimeFailure,
    influence: &SecurityLabels,
) -> Result<RecordWrite, RuntimeError> {
    let DiagnosticSite { scope, node, .. } = location;
    let invocation = node
        .map(|node| {
            InvocationId::new(scope.id, node.id(), &runtime.config.limits)
                .map_err(RuntimeError::invariant)
        })
        .transpose()?;
    Ok(insert(
        RecordFamily::Observation,
        format!("diagnostic:{id}"),
        object([
            ("scope_instance_id", Value::Text(scope.id.to_string())),
            (
                "invocation_id",
                invocation.map_or(Value::Null, |id| Value::Text(id.to_string())),
            ),
            ("canonical_path", Value::Text(path)),
            (
                "failure",
                error
                    .to_value(&runtime.config.limits)
                    .map_err(RuntimeError::invariant)?,
            ),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
        ])?,
        true,
    ))
}

pub(in crate::execution) fn binding_writes(
    scope: ScopeInstanceId,
    node: &str,
    selected: &BTreeMap<Identifier, BindingDecision>,
    runtime: &Runtime,
) -> Result<Vec<RecordWrite>, RuntimeError> {
    selected
        .iter()
        .map(|(port, binding)| {
            let (state, artifact) = binding_state(binding)?;
            let selected_edge = match binding {
                BindingDecision::Value { edge, .. } => Some(edge),
                BindingDecision::Absent { selected_edge, .. } => selected_edge.as_ref(),
                _ => None,
            };
            let failures = binding_failures(binding, runtime)?;
            Ok(insert(
                RecordFamily::Binding,
                format!("{scope}:{node}:{port}"),
                object([
                    ("state", Value::Text(state.into())),
                    ("artifact_id", artifact),
                    (
                        "selected_edge",
                        selected_edge.map_or(Value::Null, |id| Value::Text(id.to_string())),
                    ),
                    ("failures", Value::Array(failures)),
                    (
                        "influence_labels",
                        binding.influence().to_value(&runtime.config.limits)?,
                    ),
                ])?,
                true,
            ))
        })
        .collect()
}

fn binding_state(binding: &BindingDecision) -> Result<(&'static str, Value), RuntimeError> {
    Ok(match binding {
        BindingDecision::Value { artifact_id, .. } => {
            ("value", Value::Text(artifact_id.to_string()))
        },
        BindingDecision::Absent { .. } => ("absent", Value::Null),
        BindingDecision::Failed { .. } => ("failed", Value::Null),
        BindingDecision::Pending { .. } => return Err(err()),
    })
}

fn binding_failures(
    binding: &BindingDecision,
    runtime: &Runtime,
) -> Result<Vec<Value>, RuntimeError> {
    let failures = if let BindingDecision::Failed { failures, .. } = binding {
        failures
            .iter()
            .map(|f| {
                object([
                    ("edge", Value::Text(f.edge.to_string())),
                    (
                        "error",
                        f.error
                            .to_value(&runtime.config.limits)
                            .map_err(RuntimeError::invariant)?,
                    ),
                    (
                        "source_error",
                        f.source_error
                            .as_ref()
                            .map(|e| {
                                e.to_value(&runtime.config.limits)
                                    .map_err(RuntimeError::invariant)
                            })
                            .transpose()?
                            .unwrap_or(Value::Null),
                    ),
                    ("causes", encode_causes(&f.causes)?),
                ])
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![]
    };
    Ok(failures)
}
