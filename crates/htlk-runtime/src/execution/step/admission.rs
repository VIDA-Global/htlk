//! Guard-first node admission, input validation and precondition settlement.
use super::*;
use crate::records::InputManifest;
type Decisions = BTreeMap<Identifier, BindingDecision>;
struct Admission<'a> {
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    scope: &'a ScopeState,
    node: &'a Node,
    record: &'a StoredRecord,
}
pub(super) async fn admit(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
) -> Result<bool, RuntimeError> {
    let (guard, write) = guard(
        runtime,
        lease,
        scope,
        ExpressionSite::NodeGuard(node.id().clone()),
        format!("{}:node:{}", scope.id, node.id()),
    )
    .await?;
    if let Some(write) = write {
        commit(
            runtime,
            lease,
            format!("guard:{}", write.key.id),
            vec![write],
            None,
        )
        .await?;
        return Ok(true);
    }
    let admission = Admission {
        runtime,
        lease,
        scope,
        node,
        record,
    };
    match guard.state {
        GuardState::Pending => Ok(false),
        GuardState::Value(false) => {
            admission
                .finish(NodeCompletion::Skipped, guard.influence, vec![])
                .await
        }
        GuardState::Error(failure) => {
            admission
                .finish(NodeCompletion::Failed(failure), guard.influence, vec![])
                .await
        }
        GuardState::Value(true) => admission.inputs(guard).await,
    }
}
impl Admission<'_> {
    async fn finish(
        &self,
        completion: NodeCompletion,
        influence: SecurityLabels,
        writes: Vec<RecordWrite>,
    ) -> Result<bool, RuntimeError> {
        finish_node(
            self.runtime,
            self.lease,
            self.record,
            completion,
            influence,
            writes,
        )
        .await?;
        Ok(true)
    }
    fn writes(&self, selected: &Decisions) -> Result<Vec<RecordWrite>, RuntimeError> {
        binding_writes(
            self.scope.id,
            self.node.id().as_str(),
            selected,
            self.runtime,
        )
    }
    async fn inputs(&self, guard: GuardEvaluation) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            ..
        } = *self;
        let destinations = node
            .fields()
            .inputs
            .iter()
            .map(|(port, _)| {
                (
                    port.clone(),
                    EdgeDestination::Input {
                        node: node.id().clone(),
                        port: port.clone(),
                    },
                )
            })
            .collect();
        let (selected, writes) = bindings(runtime, lease, scope, destinations).await?;
        if !writes.is_empty() {
            commit(
                runtime,
                lease,
                format!(
                    "input-guards:{}",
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
        self.reduce(guard, selected).await
    }
    async fn reduce(
        &self,
        guard: GuardEvaluation,
        selected: Decisions,
    ) -> Result<bool, RuntimeError> {
        let gate = binding::reduce_admission(
            guard,
            &self.node.fields().inputs,
            &selected,
            &self.runtime.config.limits,
        )
        .map_err(RuntimeError::invariant)?;
        match gate {
            AdmissionDecision::Pending => {
                self.defer(&selected);
                Ok(false)
            }
            AdmissionDecision::InputsFailed {
                failures,
                influence,
            } => {
                self.finish(
                    NodeCompletion::Failed(failures[0].failures[0].error.clone()),
                    influence,
                    self.writes(&selected)?,
                )
                .await
            }
            AdmissionDecision::RequiredAbsent { influence, .. } => {
                self.finish(NodeCompletion::Skipped, influence, self.writes(&selected)?)
                    .await
            }
            AdmissionDecision::InputsReady(influence) => self.validate(&selected, influence).await,
            _ => Err(err()),
        }
    }
    fn defer(&self, selected: &Decisions) {
        let Self { node, record, .. } = *self;
        // Only index a known selected pending source behind recorded,
        // unconditional guards. Unsettled conditional guards stay on the
        // ordinary reducer so lazy evaluation and error order do not change.
        if matches!(
            node.fields().guard.kind(),
            ExpressionKind::Literal(ScalarLiteral::Boolean(true))
        ) {
            for (port, decision) in selected {
                if !decision.is_pending() {
                    continue;
                }
                if let Some(producer) = self.producer(port) {
                    if PURE_DRAFT.try_with(|_| ()).is_err() {
                        working::with(|set| set.defer(&record.key.id, &producer.key.id));
                    }
                    break;
                }
            }
        }
    }
    fn producer(&self, port: &Identifier) -> Option<&StoredRecord> {
        let Self { node, scope, .. } = *self;
        let mut edges = scope.definition.fields().edges.iter().filter(|edge| matches!(edge.destination(), EdgeDestination::Input { node: dest, port: target } if dest == node.id() && target == port));
        let edge = edges.next()?;
        if edges.next().is_some()
            || !matches!(
                edge.guard().kind(),
                ExpressionKind::Literal(ScalarLiteral::Boolean(true))
            )
        {
            return None;
        }
        let EdgeSource::Output { node, .. } = edge.source() else {
            return None;
        };
        scope
            .nodes
            .get(node)
            .filter(|producer| !producer.final_record)
    }
    async fn validate(
        &self,
        selected: &Decisions,
        influence: SecurityLabels,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            scope,
            node,
            ..
        } = *self;
        let validation = validate_selected(
            runtime,
            scope,
            &node.fields().inputs,
            selected,
            &influence,
            Boundary::Input,
        )
        .await?;
        let manifest = match validation {
            Ok(manifest) => manifest,
            Err(rejected) => {
                let mut writes = binding_writes(scope.id, node.id().as_str(), selected, runtime)?;
                writes.extend(validation_diagnostics(
                    runtime,
                    scope,
                    Some(node),
                    "inputs",
                    &rejected.diagnostics,
                    &influence,
                )?);
                return self
                    .finish(NodeCompletion::Failed(rejected.primary), influence, writes)
                    .await;
            }
        };
        self.preconditions(selected, &manifest).await
    }
    async fn preconditions(
        &self,
        selected: &Decisions,
        manifest: &InputManifest,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            record,
            ..
        } = *self;
        let temporary = replace(
            &record.payload,
            [
                ("inputs", manifest.to_value(&runtime.config.limits)?),
                (
                    "influence_labels",
                    manifest
                        .influence_labels()
                        .to_value(&runtime.config.limits)?,
                ),
            ],
        )?;
        let evaluated = self.evaluate(&temporary).await?;
        let error = condition_error(&evaluated, FailureCode::Preconditions);
        if let Some(error) = error {
            let mut writes = binding_writes(scope.id, node.id().as_str(), selected, runtime)?;
            writes.push(contract_diagnostic(
                runtime,
                DiagnosticSite {
                    scope,
                    node: Some(node),
                    site: "preconditions",
                    revision: record.revision,
                },
                &error,
                &evaluated.influence,
            )?);
            finish_node(
                runtime,
                lease,
                record,
                NodeCompletion::Failed(error),
                evaluated.influence,
                writes,
            )
            .await?;
            return Ok(true);
        }
        self.activate(selected, manifest, temporary).await
    }
    async fn evaluate(
        &self,
        temporary: &Value,
    ) -> Result<crate::influence::InfluencedEvaluation, RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            ..
        } = *self;
        let frame = frame(
            runtime,
            lease,
            scope,
            Some((temporary, &node.fields().inputs)),
            None,
        )
        .await?;
        frame.evaluate(
            &scope.executable,
            &scope.site,
            &ExpressionSite::NodePreconditions(node.id().clone()),
        )
    }
    async fn activate(
        &self,
        selected: &Decisions,
        manifest: &InputManifest,
        temporary: Value,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            record,
            ..
        } = *self;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        let (effective, deadline) = self.limits(now)?;
        let payload = replace(
            &temporary,
            [
                ("status", Value::Text("active".into())),
                ("reason", Value::Text("ready".into())),
                (
                    "input_checkpoint",
                    Value::Bytes(manifest.encode(&runtime.config.limits)?),
                ),
                ("input_hash", Value::Text(manifest.input_hash().to_string())),
                ("admitted_at_ms", Value::Integer(now)),
                ("deadline_ms", Value::Integer(deadline)),
                (
                    "effective_limits",
                    effective
                        .to_value(&runtime.config.limits)
                        .map_err(RuntimeError::invariant)?,
                ),
            ],
        )?;
        let mut writes = binding_writes(scope.id, node.id().as_str(), selected, runtime)?;
        writes.push(update(record, payload, false));
        commit(
            runtime,
            lease,
            format!("admit:{}", record.key.id),
            writes,
            None,
        )
        .await?;
        Ok(true)
    }
    fn limits(&self, now: i64) -> Result<(ExecutionLimits, i64), RuntimeError> {
        let Self {
            runtime,
            scope,
            node,
            ..
        } = *self;
        let inherited = ExecutionLimits::from_value(
            field(&scope.record.payload, "effective_limits")?,
            &runtime.config.limits,
        )
        .map_err(RuntimeError::invariant)?;
        let effective = crate::run::min_limits(&[&inherited, &node.fields().limits])?;
        let deadline = now
            .checked_add(
                i64::try_from(effective.timeout_ms().ok_or_else(err)?)
                    .map_err(RuntimeError::invariant)?,
            )
            .ok_or_else(err)?
            .min(number(&scope.record.payload, "deadline_ms")?);
        Ok((effective, deadline))
    }
}
