//! Validate next and output values before evaluating the termination condition.
use super::*;
use crate::{
    binding::BindingDecision,
    execution::{control, frame::Slot},
    records::InputManifest,
};
type Decisions = std::collections::BTreeMap<Identifier, BindingDecision>;

struct Iteration<'a> {
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    scope: &'a ScopeState,
}

struct Selection {
    next: Decisions,
    outputs: Decisions,
}

struct Values {
    next: Value,
    outputs: Value,
}

pub(in crate::execution) async fn close_iteration(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
) -> Result<bool, RuntimeError> {
    let next_dest = scope
        .definition
        .fields()
        .carried
        .iter()
        .map(|(n, _)| (n.clone(), EdgeDestination::Next(n.clone())))
        .collect();
    let out_dest = scope
        .definition
        .fields()
        .outputs
        .iter()
        .map(|(n, _)| (n.clone(), EdgeDestination::Output(n.clone())))
        .collect();
    let (next, mut writes) = step::bindings(runtime, lease, scope, next_dest).await?;
    let (outputs, other) = step::bindings(runtime, lease, scope, out_dest).await?;
    writes.extend(other);
    if !writes.is_empty() {
        step::commit(
            runtime,
            lease,
            format!(
                "iteration-guards:{}",
                writes
                    .iter()
                    .map(|w| w.key.id.as_str())
                    .collect::<Vec<_>>()
                    .join("|")
            ),
            writes,
            None,
        )
        .await?;
        return Ok(true);
    }
    if next
        .values()
        .chain(outputs.values())
        .any(BindingDecision::is_pending)
    {
        return Ok(false);
    }
    Iteration { runtime, lease, scope }
        .validate(Selection { next, outputs }, writes)
        .await
}

impl Iteration<'_> {
    async fn validate(
        &self,
        selection: Selection,
        mut writes: Vec<RecordWrite>,
    ) -> Result<bool, RuntimeError> {
        let Self { runtime, scope, .. } = *self;
        let influence = selection.record(runtime, scope, &mut writes)?;
        let validations = self.validate_ports(&selection, &influence).await?;
        let (next_manifest, output_manifest) =
            match validations.manifests(runtime, scope, &influence, &mut writes)? {
                Ok(pair) => pair,
                Err(error) => return self.fail(error, influence, writes).await,
            };
        if selection.missing(scope) {
            return self
                .fail(
                    RuntimeFailure::new(FailureCode::OutputMissing),
                    influence,
                    writes,
                )
                .await;
        }
        let next = next_manifest.to_value(&runtime.config.limits)?;
        let outputs = output_manifest.to_value(&runtime.config.limits)?;
        self.evaluate(Values { next, outputs }, influence, writes)
            .await
    }

    async fn fail(
        &self,
        error: RuntimeFailure,
        influence: SecurityLabels,
        writes: Vec<RecordWrite>,
    ) -> Result<bool, RuntimeError> {
        step::scope_failure_with(
            self.runtime,
            self.lease,
            self.scope,
            error,
            influence,
            writes,
        )
        .await?;
        Ok(true)
    }

    async fn validate_ports(
        &self,
        selection: &Selection,
        influence: &SecurityLabels,
    ) -> Result<Validations, RuntimeError> {
        let Self { runtime, scope, .. } = *self;
        let Selection { next, outputs } = selection;
        let relaxed = |ports: &PortTable| {
            PortTable::new(
                ports
                    .iter()
                    .map(|(n, p)| (n.clone(), Port::new(p.value_type().clone(), false)))
                    .collect(),
                &runtime.config.limits,
            )
            .map_err(RuntimeError::invariant)
        };
        let next_validation = validate_selected(
            runtime,
            scope,
            &relaxed(&scope.definition.fields().carried)?,
            next,
            influence,
            Boundary::Output,
        )
        .await?;
        let output_validation = validate_selected(
            runtime,
            scope,
            &relaxed(&scope.definition.fields().outputs)?,
            outputs,
            influence,
            Boundary::Output,
        )
        .await?;
        Ok(Validations {
            next_validation,
            output_validation,
        })
    }

    async fn until(
        &self,
        values: &Values,
        influence: &SecurityLabels,
    ) -> Result<crate::influence::InfluencedEvaluation, RuntimeError> {
        let Self {
            runtime, lease, scope, ..
        } = *self;
        let Values { next, outputs } = values;
        let mut frame = step::frame(
            runtime,
            lease,
            scope,
            None,
            Some((outputs, &scope.definition.fields().outputs)),
        )
        .await?;
        frame.influence.base = influence.clone();
        for (name, value) in map(next)?.iter() {
            frame.bind(
                ValueReference::Next(name.parse().map_err(RuntimeError::invariant)?),
                entry(value)?.map_or(Slot::Absent, Slot::Artifact),
                influence.clone(),
            );
        }
        let until = frame.evaluate(&scope.executable, &scope.site, &ExpressionSite::Until)?;
        Ok(until)
    }

    async fn evaluate(
        &self,
        values: Values,
        influence: SecurityLabels,
        mut writes: Vec<RecordWrite>,
    ) -> Result<bool, RuntimeError> {
        let Self { runtime, scope, .. } = *self;
        let until = self.until(&values, &influence).await?;
        let influence = influence.union(&until.influence, &runtime.config.limits)?;
        let value = match until.result {
            Ok(result) => match result.value {
                EvaluationValue::Present(Value::Bool(v)) => v,
                _ => {
                    return self
                        .fail(
                            RuntimeFailure::new(FailureCode::Invariant),
                            influence,
                            writes,
                        )
                        .await;
                },
            },
            Err(error) => {
                writes.push(step::contract_diagnostic(
                    runtime,
                    step::DiagnosticSite {
                        scope,
                        node: None,
                        site: "until",
                        revision: scope.record.revision,
                    },
                    &RuntimeFailure::new(error.code()),
                    &influence,
                )?);
                return self
                    .fail(RuntimeFailure::new(error.code()), influence, writes)
                    .await;
            },
        };
        self.publish(values, value, influence, writes).await
    }

    async fn publish(
        &self,
        values: Values,
        value: bool,
        influence: SecurityLabels,
        mut writes: Vec<RecordWrite>,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime, lease, scope, ..
        } = *self;
        let Values { next, outputs } = values;
        let payload = replace(
            &scope.record.payload,
            [
                ("status", Value::Text("succeeded".into())),
                ("outputs", outputs),
                ("next", next),
                ("until", Value::Bool(value)),
                (
                    "influence_labels",
                    influence.to_value(&runtime.config.limits)?,
                ),
            ],
        )?;
        let fresh = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        if fresh >= number(&scope.record.payload, "deadline_ms")? {
            if step::drafting() {
                return Ok(false);
            }
            control::stop(
                runtime,
                lease,
                control::Target::Scope(scope.id.to_string()),
                FailureCode::Timeout,
                false,
                vec![],
            )
            .await?;
            return Ok(true);
        }
        writes.push(update(&scope.record, payload, true));
        step::commit(
            runtime,
            lease,
            format!("iteration-close:{}", scope.id),
            writes,
            None,
        )
        .await?;
        Ok(true)
    }
}

impl Selection {
    fn record(
        &self,
        runtime: &Runtime,
        scope: &ScopeState,
        writes: &mut Vec<RecordWrite>,
    ) -> Result<SecurityLabels, RuntimeError> {
        let Self { next, outputs } = self;
        writes.extend(step::binding_writes(scope.id, "$next", next, runtime)?);
        writes.extend(step::binding_writes(
            scope.id, "$outputs", outputs, runtime,
        )?);
        let base = labels(&scope.record.payload, &runtime.config.limits)?;
        Ok(SecurityLabels::combine(
            std::iter::once(&base).chain(
                next.values()
                    .chain(outputs.values())
                    .map(BindingDecision::influence),
            ),
            &runtime.config.limits,
        )?)
    }

    fn missing(&self, scope: &ScopeState) -> bool {
        let Self { next, outputs } = self;
        for (ports, selected) in [
            (&scope.definition.fields().carried, next),
            (&scope.definition.fields().outputs, outputs),
        ] {
            for (name, port) in ports.iter() {
                if port.required() && matches!(selected[name], BindingDecision::Absent { .. }) {
                    return true;
                }
            }
        }
        false
    }
}

use crate::execution::boundary::SelectionValidation;

struct Validations {
    next_validation: SelectionValidation,
    output_validation: SelectionValidation,
}

impl Validations {
    fn manifests(
        self,
        runtime: &Runtime,
        scope: &ScopeState,
        influence: &SecurityLabels,
        writes: &mut Vec<RecordWrite>,
    ) -> Result<Result<(InputManifest, InputManifest), RuntimeFailure>, RuntimeError> {
        let Self {
            next_validation,
            output_validation,
        } = self;
        writes.extend(step::validation_diagnostics(
            runtime,
            scope,
            None,
            "carried",
            next_validation
                .as_ref()
                .err()
                .map_or(&[], |failure| failure.diagnostics.as_slice()),
            influence,
        )?);
        writes.extend(step::validation_diagnostics(
            runtime,
            scope,
            None,
            "outputs",
            output_validation
                .as_ref()
                .err()
                .map_or(&[], |failure| failure.diagnostics.as_slice()),
            influence,
        )?);
        Ok(match (next_validation, output_validation) {
            (Ok(next), Ok(outputs)) => Ok((next, outputs)),
            (Err(failure), _) | (_, Err(failure)) => Err(failure.primary),
        })
    }
}
