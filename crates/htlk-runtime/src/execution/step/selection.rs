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

/// A draft is tied to one run and one immutable executable. A sibling
/// revision changes only that node's outcome, cause, labels and output slots.
/// The evaluation meter, permission decisions, values and faults are never
/// carried to another expression.
pub(super) struct GuardFrame {
    context: HostContext,
    scope: ScopeInstanceId,
    revision: i64,
    versions: Vec<i64>,
    frame: Frame,
}

impl GuardFrame {
    async fn load(
        runtime: &Arc<Runtime>,
        lease: &RunLease,
        scope: &ScopeState,
    ) -> Result<Box<Self>, RuntimeError> {
        let cached = PURE_DRAFT.with(|draft| draft.borrow_mut().guard_frame.take());
        let nodes = &scope.definition.fields().nodes;
        if let Some(mut prior) = cached
            && prior.scope == scope.id
            && prior.context == scope.context
            && prior.revision == scope.record.revision
            && prior.versions.len() == nodes.len()
            && scope.nodes.len() == nodes.len()
        {
            prior.refresh(scope)?;
            return Ok(prior);
        }
        let versions = nodes
            .iter()
            .map(|node| scope.nodes.get(node.id()).map_or(0, |r| r.revision))
            .collect();
        Ok(Box::new(Self {
            context: scope.context.clone(),
            scope: scope.id,
            revision: scope.record.revision,
            versions,
            frame: frame(runtime, lease, scope, None, None).await?,
        }))
    }

    fn refresh(&mut self, scope: &ScopeState) -> Result<(), RuntimeError> {
        let nodes = &scope.definition.fields().nodes;
        let digest = digest(&scope.record.payload, "definition_digest")?;
        for (index, (node, version)) in nodes.iter().zip(&mut self.versions).enumerate() {
            let record = scope.nodes.get(node.id()).ok_or_else(err)?;
            if *version != record.revision {
                self.frame.sibling(index, node, record, digest)?;
                *version = record.revision;
            }
        }
        Ok(())
    }
}

pub(super) async fn guard(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    site: ExpressionSite,
    id: String,
) -> Result<(GuardEvaluation, Option<RecordWrite>), RuntimeError> {
    if let Ok(result) = PURE_DRAFT.try_with(|draft| {
        draft
            .borrow_mut()
            .charge_guard(&id, runtime.tuning.max_guard_index_bytes)
    }) {
        result?;
    }
    let key = key(RecordFamily::Guard, &id);
    let existing = guard_record(runtime, lease, scope, &key).await;
    match existing {
        Ok(record) => return Ok((restore(&record, &runtime.config.limits)?, None)),
        Err(StoreError::Missing) => {},
        Err(error) => return Err(error.into()),
    }
    let evaluation = evaluate_guard(runtime, lease, scope, site).await?;
    let result = guard_result(evaluation);
    if matches!(result.state, GuardState::Pending) {
        return Ok((result, None));
    }
    let payload = encode_guard(&result, &runtime.config.limits)?;
    Ok((result, Some(insert(RecordFamily::Guard, id, payload, true))))
}

async fn guard_record(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    key: &crate::store::RecordKey,
) -> Result<StoredRecord, StoreError> {
    // Guard identities belong to this scope instance. Until the opening
    // commits, only earlier proposals in this draft can have decided one.
    let proposed = PURE_DRAFT
        .try_with(|draft| {
            let draft = draft.borrow();
            if draft.opens(&scope.record.key) {
                Some(draft.record(key))
            } else {
                working::with(|set| {
                    set.covers_guards(&scope.record.key)
                        .then(|| draft.record(key).or_else(|| set.get(key)))
                })
                .flatten()
            }
        })
        .ok()
        .flatten();
    match proposed {
        Some(record) => record.ok_or(StoreError::Missing),
        None => scheduling_record(runtime, lease, key).await,
    }
}

async fn evaluate_guard(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    site: ExpressionSite,
) -> Result<crate::influence::InfluencedEvaluation, RuntimeError> {
    let evaluation = if drafting() {
        let mut saved = GuardFrame::load(runtime, lease, scope).await?;
        let result = saved
            .frame
            .evaluate(&scope.executable, &scope.site, &site)?;
        saved.frame.finish_expression();
        PURE_DRAFT.with(|draft| draft.borrow_mut().guard_frame = Some(saved));
        result
    } else {
        frame(runtime, lease, scope, None, None).await?.evaluate(
            &scope.executable,
            &scope.site,
            &site,
        )?
    };
    Ok(evaluation)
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

#[cfg(all(test, feature = "sqlite"))]
#[actix::test]
async fn changed_sibling_refreshes_guard_outcome_in_place() {
    use crate::{EvaluationContext, EvaluationOutcome};
    let (runtime, actor, lease, wait) = tests::waiting_run().await;
    let before = tests::root_state(&runtime, &lease).await;
    tests::accept_reply(&runtime, &actor, &lease, wait).await;
    tick(runtime.clone(), lease.clone(), 1).await.unwrap();
    let after = tests::root_state(&runtime, &lease).await;
    let review: Identifier = "review".parse().unwrap();
    PURE_DRAFT
        .scope(Default::default(), async {
            let first = GuardFrame::load(&runtime, &lease, &before).await.unwrap();
            assert!(matches!(
                first.frame.outcome(&review),
                Some(EvaluationOutcome::Pending)
            ));
            let ptr = std::ptr::from_ref(first.as_ref());
            PURE_DRAFT.with(|d| d.borrow_mut().guard_frame = Some(first));
            let second = GuardFrame::load(&runtime, &lease, &after).await.unwrap();
            assert_eq!(ptr, std::ptr::from_ref(second.as_ref()));
            assert!(matches!(
                second.frame.outcome(&review),
                Some(EvaluationOutcome::Succeeded)
            ));
        })
        .await;
}
