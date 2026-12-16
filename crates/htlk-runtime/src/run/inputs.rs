//! Validate inputs before reserving a run, then freeze the manifest and evaluate its contract.
use super::*;
use crate::Port;
type Cached = BTreeMap<ArtifactId, (Arc<ArtifactMetadata>, Arc<Value>)>;
type Frozen = (InputManifest, Vec<PreparedArtifact>, Option<RuntimeFailure>);
pub(super) struct BoundInput {
    name: Identifier,
    value: Option<Arc<Value>>,
    source: Option<Arc<ArtifactMetadata>>,
    boundary_labels: SecurityLabels,
}
impl Admission<'_> {
    pub(super) async fn bind(&self) -> Result<Vec<BoundInput>, RuntimeError> {
        let root = self.root();
        let RunStartRequest {
            context,
            fingerprint,
            ..
        } = self.start;
        let mut bound = Vec::new();
        let mut cached = Cached::new();
        let mut values_budget = RecordAccounting::new(&self.runtime.config.limits)?;
        values_budget
            .collection(root.fields().inputs.len(), 0)
            .map_err(|_| RuntimeError::failure(FailureCode::Input))?;
        let mut labels_budget = RecordAccounting::new(&self.runtime.config.limits)?;
        for (name, port) in root.fields().inputs.iter() {
            let (value, source) = self
                .resolve(name, port, &mut cached, &mut values_budget)
                .await?;
            let labels =
                self.runtime
                    .policy
                    .input_labels(context, fingerprint, name, value.as_deref())?;
            labels_budget
                .value(&labels.to_value(&self.runtime.config.limits)?, 0)
                .map_err(|_| RuntimeError::failure(FailureCode::Input))?;
            bound.push(BoundInput {
                name: name.clone(),
                value,
                source,
                boundary_labels: labels,
            });
        }
        Ok(bound)
    }
    async fn resolve(
        &self,
        name: &Identifier,
        port: &Port,
        cached: &mut Cached,
        values_budget: &mut RecordAccounting<'_>,
    ) -> Result<(Option<Arc<Value>>, Option<Arc<ArtifactMetadata>>), RuntimeError> {
        Ok(match self.start.inputs.get(name) {
            None if port.required() => return Err(RuntimeError::failure(FailureCode::Input)),
            None => (None, None),
            Some(InputValue::Inline(value)) => {
                self.validate(values_budget, name, value, port)?;
                (Some(Arc::new(value.clone())), None)
            }
            Some(InputValue::Artifact(id)) => {
                let (metadata, value) = self.read(*id, cached).await?;
                self.validate(values_budget, name, &value, port)?;
                (Some(value), Some(metadata))
            }
        })
    }
    async fn read(
        &self,
        id: ArtifactId,
        cached: &mut Cached,
    ) -> Result<(Arc<ArtifactMetadata>, Arc<Value>), RuntimeError> {
        if let Some(pair) = cached.get(&id) {
            return Ok(pair.clone());
        }
        let accepted = self.runtime.read_artifact(self.start.context, id).await?;
        let pair = (Arc::new(accepted.metadata), Arc::new(accepted.value));
        cached.insert(id, pair.clone());
        Ok(pair)
    }
    fn validate(
        &self,
        budget: &mut RecordAccounting<'_>,
        name: &Identifier,
        value: &Value,
        port: &Port,
    ) -> Result<(), RuntimeError> {
        let executable = self.executable;
        charge_input(budget, name, value)?;
        validate_typed_value(
            value,
            port.value_type(),
            Some(executable.schemas()),
            &self.runtime.config.limits,
            &executable.policy().fields().evaluator_limits,
        )
        .map(|_| ())
        .map_err(|e| RuntimeError::failure(FailureCode::for_evaluation(&e, FailureBoundary::Input)))
    }
    pub(super) fn freeze(
        &self,
        run_id: &RunId,
        bound: &[BoundInput],
    ) -> Result<Frozen, RuntimeError> {
        let executable = self.executable;
        let root = self.root();
        let mut entries = Vec::new();
        let mut artifacts = Vec::new();
        let mut frame = EvaluationFrame::default();
        let preconditions = executable
            .graphs()
            .plan(&ScopeUse::Root)
            .and_then(|plan| plan.environment(&ExpressionSite::Preconditions))
            .ok_or_else(|| RuntimeError::failure(FailureCode::Invariant))?;
        for input in bound {
            let entry = self.entry(input, run_id, &mut artifacts)?;
            if preconditions
                .references
                .contains_key(&ValueReference::Input(input.name.clone()))
            {
                self.bind_reference(&mut frame, input)?;
            }
            entries.push((input.name.clone(), entry));
        }
        let influence = SecurityLabels::combine(
            bound.iter().map(|input| &input.boundary_labels),
            &self.runtime.config.limits,
        )?;
        let manifest = InputManifest::freeze(
            &root.fields().inputs,
            entries,
            influence,
            &self.runtime.config.limits,
        )?;

        let failure = self.preconditions(run_id, &frame, &manifest, preconditions)?;
        Ok((manifest, artifacts, failure))
    }
    fn entry(
        &self,
        input: &BoundInput,
        run_id: &RunId,
        artifacts: &mut Vec<PreparedArtifact>,
    ) -> Result<ManifestEntry, RuntimeError> {
        let root = self.root();
        Ok(match (&input.value, &input.source) {
            (None, _) => ManifestEntry::Absent,
            (Some(_), Some(metadata)) => manifest_value(metadata),
            (Some(value), None) => {
                let ty = root
                    .fields()
                    .inputs
                    .get(input.name.as_str())
                    .expect("validated declared input")
                    .value_type();
                let prepared = PreparedArtifact::new(
                    self.executable,
                    ArtifactInput {
                        producer: ArtifactProducer::RunInput {
                            run_id: run_id.clone(),
                            extension_number: 0,
                            port: input.name.clone(),
                        },
                        value_type: ty,
                        value,
                        input_artifact_ids: vec![],
                        security_labels: input.boundary_labels.clone(),
                        accepted_at: self.now,
                    },
                    &self.runtime.config.limits,
                )?;

                let entry = manifest_value(prepared.metadata());
                artifacts.push(prepared);
                entry
            }
        })
    }
    fn bind_reference(
        &self,
        frame: &mut EvaluationFrame,
        input: &BoundInput,
    ) -> Result<(), RuntimeError> {
        frame
            .bind(
                ValueReference::Input(input.name.clone()),
                vec![],
                Ok(input.value.as_ref().map_or(EvaluationValue::Absent, |v| {
                    EvaluationValue::Present(v.as_ref().clone())
                })),
                &self.runtime.config.limits,
            )
            .map_err(|e| {
                RuntimeError::failure(FailureCode::for_evaluation(&e, FailureBoundary::Input))
            })
    }
    fn preconditions(
        &self,
        run_id: &RunId,
        frame: &EvaluationFrame,
        manifest: &InputManifest,
        preconditions: &crate::ExpressionTypeEnvironment,
    ) -> Result<Option<RuntimeFailure>, RuntimeError> {
        let context = self.start.context;
        let environment = InfluenceEnvironment {
            base: manifest.influence_labels().clone(),
            references: preconditions
                .references
                .keys()
                .map(|reference| (reference.clone(), ReferenceInfluence::default()))
                .collect(),
            outcomes: BTreeMap::new(),
        };
        let scope_id = ScopeInstanceId::root(run_id, &self.runtime.config.limits)
            .map_err(|_| RuntimeError::failure(FailureCode::Invariant))?;
        let authorize = |labels: &SecurityLabels| {
            self.runtime.policy.authorize(
                context,
                Authorization::ReadBoundary {
                    run_id,
                    scope_instance_id: scope_id,
                    labels,
                },
            )
        };
        let guarded =
            InfluenceContext::new(frame, &environment, &authorize, &self.runtime.config.limits)?;
        let evaluation = guarded.evaluate(
            self.executable,
            &ScopeUse::Root,
            &ExpressionSite::Preconditions,
        )?;
        let failure = match evaluation.result {
            Ok(result) => match result.value {
                EvaluationValue::Present(Value::Bool(true)) => None,
                EvaluationValue::Present(Value::Bool(false)) => {
                    Some(RuntimeFailure::new(FailureCode::Preconditions))
                }
                _ => Some(RuntimeFailure::new(FailureCode::Invariant)),
            },
            Err(error) => Some(RuntimeFailure::new(error.code())),
        };
        Ok(failure)
    }
}
fn manifest_value(metadata: &ArtifactMetadata) -> ManifestEntry {
    ManifestEntry::Value {
        artifact_id: metadata.artifact_id(),
        content_digest: metadata.content_digest(),
        security_labels: metadata.security_labels().clone(),
    }
}
fn charge_input(
    accounting: &mut RecordAccounting<'_>,
    name: &Identifier,
    value: &Value,
) -> Result<(), RuntimeError> {
    accounting
        .collection(2, 1)
        .and_then(|()| accounting.text(name.as_str(), 2))
        .and_then(|()| accounting.value(value, 2))
        .map_err(|_| RuntimeError::failure(FailureCode::Input))
}
