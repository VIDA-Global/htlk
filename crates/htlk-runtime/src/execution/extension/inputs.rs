//! Account and validate inherited values only when no replacement was supplied.
use super::*;
use crate::artifact::ArtifactMetadata;
use htlk_executable::Port;
struct Inputs<'a> {
    attempt: &'a Attempt<'a>,
    previous: &'a Previous,
    inherited: &'a BTreeMap<Identifier, ManifestEntry>,
    values_budget: RecordAccounting<'a>,
    artifacts: Vec<PreparedArtifact>,
    protection: Vec<SecurityLabels>,
}
impl Attempt<'_> {
    pub(super) async fn inputs(
        &self,
        previous: &Previous,
        inherited: &BTreeMap<Identifier, ManifestEntry>,
    ) -> Result<(InputManifest, Vec<PreparedArtifact>), RuntimeError> {
        let Self { runtime, root, .. } = *self;
        let supplied = &self.request.inputs;
        if supplied
            .keys()
            .any(|k| root.fields().inputs.get(k.as_str()).is_none())
        {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let mut entries = Vec::new();
        let mut values_budget = RecordAccounting::new(&runtime.config.limits)?;
        values_budget
            .collection(root.fields().inputs.len(), 0)
            .map_err(input_limit)?;
        let mut inputs = Inputs {
            attempt: self,
            previous,
            inherited,
            values_budget,
            artifacts: vec![],
            protection: vec![previous.original.influence_labels().clone()],
        };
        for (name, port) in root.fields().inputs.iter() {
            entries.push((
                name.clone(),
                inputs.entry(name, port, supplied.get(name)).await?,
            ));
        }
        let Inputs {
            protection,
            artifacts,
            ..
        } = inputs;
        let labels = SecurityLabels::combine(protection.iter(), &runtime.config.limits)?;
        Ok((
            InputManifest::freeze(
                &root.fields().inputs,
                entries,
                labels,
                &runtime.config.limits,
            )?,
            artifacts,
        ))
    }
}
impl Inputs<'_> {
    async fn entry(
        &mut self,
        name: &Identifier,
        port: &Port,
        supplied: Option<&InputValue>,
    ) -> Result<ManifestEntry, RuntimeError> {
        let runtime = self.attempt.runtime;
        let context = &self.attempt.command.context;
        let value = match supplied {
            None => {
                if let Some(entry) = self.inherited.get(name) {
                    return self.inherit(name, port, entry).await;
                }
                if port.required() {
                    return Err(RuntimeError::failure(FailureCode::Input));
                }
                None
            }
            Some(InputValue::Inline(value)) => Some((value.clone(), None)),
            Some(InputValue::Artifact(id)) => {
                let accepted = runtime.read_artifact(context, *id).await?;
                Some((accepted.value, Some(accepted.metadata)))
            }
        };
        let labels = self.labels(name, value.as_ref().map(|(v, _)| v))?;
        let Some((value, metadata)) = value else {
            return Ok(ManifestEntry::Absent);
        };
        self.validate(&value, port)?;
        if let Some(metadata) = metadata {
            return Ok(entry(&metadata));
        }
        self.prepare(name, port, &value, labels)
    }
    async fn inherit(
        &mut self,
        name: &Identifier,
        port: &Port,
        entry: &ManifestEntry,
    ) -> Result<ManifestEntry, RuntimeError> {
        let value = if let ManifestEntry::Value { artifact_id, .. } = entry {
            let accepted = self
                .attempt
                .runtime
                .read_artifact(&self.attempt.command.context, *artifact_id)
                .await?;
            self.validate(&accepted.value, port)?;
            Some(accepted.value)
        } else {
            None
        };
        self.labels(name, value.as_ref())?;
        Ok(entry.clone())
    }
    fn labels(
        &mut self,
        name: &Identifier,
        value: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeError> {
        let runtime = self.attempt.runtime;
        let original = &self.previous.original;
        let labels = runtime.policy.input_labels(
            &self.attempt.command.context,
            self.attempt.new.fingerprint(),
            name,
            value,
        )?;
        if self.inherited.contains_key(name)
            && labels.union(original.influence_labels(), &runtime.config.limits)?
                != *original.influence_labels()
        {
            return Err(invalid());
        }
        self.protection.push(labels.clone());
        Ok(labels)
    }
    fn validate(&mut self, value: &Value, port: &Port) -> Result<(), RuntimeError> {
        let runtime = self.attempt.runtime;
        let executable = self.attempt.new;
        self.values_budget.value(value, 1).map_err(input_limit)?;
        crate::validate_typed_value(
            value,
            port.value_type(),
            Some(executable.schemas()),
            &runtime.config.limits,
            &executable.policy().fields().evaluator_limits,
        )
        .map_err(|_| RuntimeError::failure(FailureCode::Input))?;
        Ok(())
    }
    fn prepare(
        &mut self,
        name: &Identifier,
        port: &Port,
        value: &Value,
        labels: SecurityLabels,
    ) -> Result<ManifestEntry, RuntimeError> {
        let runtime = self.attempt.runtime;
        let executable = self.attempt.new;
        let run = self.attempt.lease.run_id();
        let generation = self.previous.generation as u64;
        let artifact = PreparedArtifact::new(
            executable,
            ArtifactInput {
                producer: ArtifactProducer::RunInput {
                    run_id: run.clone(),
                    extension_number: generation,
                    port: name.clone(),
                },
                value_type: port.value_type(),
                value,
                input_artifact_ids: vec![],
                security_labels: labels,
                accepted_at: runtime.clock.now_ms()?,
            },
            &runtime.config.limits,
        )?;
        let result = entry(artifact.metadata());
        self.artifacts.push(artifact);
        Ok(result)
    }
}
fn entry(metadata: &ArtifactMetadata) -> ManifestEntry {
    ManifestEntry::Value {
        artifact_id: metadata.artifact_id(),
        content_digest: metadata.content_digest(),
        security_labels: metadata.security_labels().clone(),
    }
}
