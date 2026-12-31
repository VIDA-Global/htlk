//! Bind expression frames and resolve sources only after guard selection.
use super::*;
use crate::execution::frame::Slot;
use htlk_executable::Edge;

pub(in crate::execution) async fn frame(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    own: Option<(&Value, &PortTable)>,
    proposed: Option<(&Value, &PortTable)>,
) -> Result<Frame, RuntimeError> {
    let (inputs, ports) = own.unwrap_or((&scope.record.payload, &scope.definition.fields().inputs));
    let base = labels(inputs, &runtime.config.limits)?;
    let mut frame = Frame::new(
        runtime,
        scope.context.clone(),
        lease.run_id().clone(),
        scope.id,
        base,
    );
    frame.bind_manifest(field(inputs, "inputs")?, ports, false)?;
    frame.siblings(
        &scope.nodes,
        &scope.definition.fields().nodes,
        digest(&scope.record.payload, "definition_digest")?,
    )?;
    if let Some((values, ports)) = proposed {
        bind_outputs(&mut frame, values, ports)?;
    }
    bind_carried(&mut frame, scope, &runtime.config.limits)?;
    Ok(frame)
}

fn bind_outputs(frame: &mut Frame, values: &Value, ports: &PortTable) -> Result<(), RuntimeError> {
    for (name, _) in ports.iter() {
        let value = map(values)?.get(name.as_str()).ok_or_else(err)?;
        let slot = output_slot(value)?;
        frame.bind(
            ValueReference::ScopeOutput(name.clone()),
            slot,
            SecurityLabels::default(),
        );
    }
    Ok(())
}

fn output_slot(value: &Value) -> Result<Slot, RuntimeError> {
    Ok(if text(field(value, "state")?)? == "absent" {
        Slot::Absent
    } else if let Some(value) = map(value)?.get("value") {
        Slot::Value(Arc::new(value.clone()))
    } else {
        Slot::Artifact(entry(value)?.ok_or_else(err)?)
    })
}

fn bind_carried(
    frame: &mut Frame,
    scope: &ScopeState,
    limits: &cbor::Limits,
) -> Result<(), RuntimeError> {
    if let Some(carried) = map(&scope.record.payload)?.get("carried") {
        for (name, value) in map(carried)?.iter() {
            frame.bind(
                ValueReference::Carried(name.parse().map_err(RuntimeError::invariant)?),
                entry(value)?.map_or(Slot::Absent, Slot::Artifact),
                labels(&scope.record.payload, limits)?,
            );
        }
    }
    Ok(())
}

fn guard_result(result: crate::influence::InfluencedEvaluation) -> GuardEvaluation {
    GuardEvaluation {
        state: match result.result {
            Ok(value) => match value.value {
                EvaluationValue::Pending => GuardState::Pending,
                EvaluationValue::Present(Value::Bool(v)) => GuardState::Value(v),
                _ => GuardState::Error(RuntimeFailure::new(FailureCode::Invariant)),
            },
            Err(e) => GuardState::Error(RuntimeFailure::new(e.code())),
        },
        influence: result.influence,
        causes: result.causes,
    }
}

pub(super) async fn guard(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    site: ExpressionSite,
    id: String,
) -> Result<(GuardEvaluation, Option<RecordWrite>), RuntimeError> {
    let key = key(RecordFamily::Guard, &id);
    // Guard identities belong to this scope instance. Until the opening
    // commits, only earlier proposals in this draft can have decided one.
    let proposed = PURE_DRAFT
        .try_with(|draft| {
            let draft = draft.borrow();
            draft.opens(&scope.record.key).then(|| draft.record(&key))
        })
        .ok()
        .flatten();
    let existing = match proposed {
        Some(record) => record.ok_or(StoreError::Missing),
        None => scheduling_record(runtime, lease, &key).await,
    };
    match existing {
        Ok(record) => return Ok((restore(&record, &runtime.config.limits)?, None)),
        Err(StoreError::Missing) => {},
        Err(error) => return Err(error.into()),
    }
    let frame = frame(runtime, lease, scope, None, None).await?;
    let result = guard_result(frame.evaluate(&scope.executable, &scope.site, &site)?);
    if matches!(result.state, GuardState::Pending) {
        return Ok((result, None));
    }
    let payload = encode_guard(&result, &runtime.config.limits)?;
    Ok((result, Some(insert(RecordFamily::Guard, id, payload, true))))
}

fn restore(record: &StoredRecord, limits: &cbor::Limits) -> Result<GuardEvaluation, RuntimeError> {
    let state = match field(&record.payload, "value")? {
        Value::Bool(v) => GuardState::Value(*v),
        Value::Null => GuardState::Error(failure(&record.payload, limits)?),
        _ => return Err(err()),
    };
    Ok(GuardEvaluation {
        state,
        influence: labels(&record.payload, limits)?,
        causes: decode_causes(map(&record.payload)?.get("causes"), limits)?,
    })
}

fn encode_guard(result: &GuardEvaluation, limits: &cbor::Limits) -> Result<Value, RuntimeError> {
    let (value, error) = match &result.state {
        GuardState::Value(v) => (Value::Bool(*v), Value::Null),
        GuardState::Error(error) => (
            Value::Null,
            error.to_value(limits).map_err(RuntimeError::invariant)?,
        ),
        GuardState::Pending => return Err(err()),
    };
    object([
        ("causes", encode_causes(&result.causes)?),
        ("value", value),
        ("failure", error),
        ("influence_labels", result.influence.to_value(limits)?),
    ])
}

fn source(
    scope: &ScopeState,
    source: &EdgeSource,
    limits: &cbor::Limits,
) -> Result<LabeledSource, RuntimeError> {
    match source {
        EdgeSource::Input(port) => manifest_source(scope, "inputs", port, limits),
        EdgeSource::Carried(port) => manifest_source(scope, "carried", port, limits),
        EdgeSource::Output { node, port } => output_source(scope, node, port, limits),
    }
}

fn manifest_source(
    scope: &ScopeState,
    field_name: &str,
    port: &Identifier,
    limits: &cbor::Limits,
) -> Result<LabeledSource, RuntimeError> {
    let value = map(field(&scope.record.payload, field_name)?)?
        .get(port.as_str())
        .ok_or_else(err)?;
    Ok(LabeledSource {
        state: entry(value)?.map_or(SourceState::Absent, SourceState::Value),
        influence: labels(&scope.record.payload, limits)?,
        cause: None,
    })
}

fn output_source(
    scope: &ScopeState,
    node: &Identifier,
    port: &Identifier,
    limits: &cbor::Limits,
) -> Result<LabeledSource, RuntimeError> {
    let producer = InvocationCheckpoint::parse(scope.nodes.get(node).ok_or_else(err)?, limits)?;
    let index = scope
        .definition
        .fields()
        .nodes
        .iter()
        .position(|n| n.id() == node)
        .ok_or_else(err)?;
    Ok(LabeledSource {
        state: producer.output(port)?,
        influence: producer.influence().clone(),
        cause: producer.cause(
            digest(&scope.record.payload, "definition_digest")?,
            index,
            limits,
        )?,
    })
}

pub(in crate::execution) async fn bindings(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    destinations: Vec<(Identifier, EdgeDestination)>,
) -> Result<(BTreeMap<Identifier, BindingDecision>, Vec<RecordWrite>), RuntimeError> {
    let mut result = BTreeMap::new();
    let mut writes = Vec::new();
    for (name, destination) in destinations {
        let edges = scope
            .definition
            .fields()
            .edges
            .iter()
            .filter(|edge| edge.destination() == &destination)
            .collect::<Vec<_>>();
        let mut guards = BTreeMap::new();
        for edge in &edges {
            let (evaluated, write) = guard(
                runtime,
                lease,
                scope,
                ExpressionSite::EdgeGuard(edge.id().clone()),
                format!("{}:edge:{}", scope.id, edge.id()),
            )
            .await?;
            if let Some(write) = write {
                writes.push(write)
            }
            guards.insert(edge.id().clone(), evaluated);
        }
        let selection = binding::select_binding(
            &edges
                .iter()
                .map(|edge| edge.id().clone())
                .collect::<Vec<_>>(),
            |id| guards[id].clone(),
            &runtime.config.limits,
        )
        .map_err(RuntimeError::invariant)?;
        let selected = resolve(selection, &edges, scope, &runtime.config.limits)?;
        result.insert(name, selected);
    }
    Ok((result, writes))
}

fn resolve(
    selection: binding::BindingSelection<'_>,
    edges: &[&Edge],
    scope: &ScopeState,
    limits: &cbor::Limits,
) -> Result<BindingDecision, RuntimeError> {
    Ok(match selection {
        binding::BindingSelection::Settled(decision) => decision,
        binding::BindingSelection::Source(selected) => {
            let edge = edges
                .iter()
                .find(|edge| edge.id() == selected.edge())
                .ok_or_else(err)?;
            selected
                .resolve(source(scope, edge.source(), limits)?)
                .map_err(RuntimeError::invariant)?
        },
    })
}
