//! Prepare outputs, evaluate the contract, then publish with final control influence.
use super::*;
use htlk_executable::Port;

pub(in crate::execution) struct OutputProposal<'a> {
    pub values: &'a Value,
    pub influence: SecurityLabels,
    pub parents: Vec<ArtifactId>,
}

pub(in crate::execution) async fn accept_node(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
    proposal: OutputProposal<'_>,
) -> Result<(), RuntimeError> {
    let acceptance = Acceptance {
        runtime,
        lease,
        scope,
        node,
        record,
    };
    let OutputProposal {
        values,
        influence,
        parents,
    } = proposal;
    let origin = acceptance.origin(parents, &influence).await?;
    processing::check()?;
    let prepared = match acceptance.prepare(values, origin).await? {
        Ok(prepared) => prepared,
        Err(code) => return finish_failure(runtime, lease, record, code, influence).await,
    };
    let post = acceptance.postconditions(values, &influence).await?;
    let influence = influence.union(&post.influence, &runtime.config.limits)?;
    if let Some(error) = condition_error(&post, FailureCode::Postconditions) {
        return acceptance.reject(error, influence).await;
    }
    let publication = acceptance.rebuild(prepared, &influence).await?;
    acceptance.publish(publication, influence).await
}

struct Acceptance<'a> {
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    scope: &'a ScopeState,
    node: &'a Node,
    record: &'a StoredRecord,
}

struct Prepared {
    outputs: Vec<(String, Value)>,
    artifacts: Vec<PreparedArtifact>,
}

struct Publication {
    outputs: Vec<(String, Value)>,
    writes: Vec<RecordWrite>,
    blobs: Vec<PreparedArtifact>,
}

struct Origin<'a> {
    invocation: InvocationId,
    now: i64,
    parents: Vec<ArtifactId>,
    influence: &'a SecurityLabels,
}

impl Acceptance<'_> {
    async fn origin<'a>(
        &self,
        mut parents: Vec<ArtifactId>,
        influence: &'a SecurityLabels,
    ) -> Result<Origin<'a>, RuntimeError> {
        let Self { runtime, record, .. } = *self;
        for (_, input) in map(field(&record.payload, "inputs")?)?.iter() {
            if let Some(id) = entry(input)? {
                parents.push(id)
            }
        }
        let invocation: InvocationId = record.key.id.parse().map_err(RuntimeError::invariant)?;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        Ok(Origin {
            invocation,
            now,
            parents,
            influence,
        })
    }

    async fn prepare(
        &self,
        values: &Value,
        origin: Origin<'_>,
    ) -> Result<Result<Prepared, FailureCode>, RuntimeError> {
        let mut prepared = Prepared {
            outputs: vec![],
            artifacts: vec![],
        };
        for (port, declared) in self.node.fields().outputs.iter() {
            let value = map(values)?.get(port.as_str()).ok_or_else(err)?;
            if let Some(error) = self
                .prepare_port(&mut prepared, &origin, port, declared, value)
                .await?
            {
                return Ok(Err(error));
            }
        }
        Ok(Ok(prepared))
    }

    async fn prepare_port(
        &self,
        prepared: &mut Prepared,
        origin: &Origin<'_>,
        port: &Identifier,
        declared: &Port,
        value: &Value,
    ) -> Result<Option<FailureCode>, RuntimeError> {
        let Prepared { outputs, artifacts } = prepared;
        let Origin {
            invocation,
            now,
            parents,
            influence,
        } = origin;
        let runtime = self.runtime;
        let scope = self.scope;
        if text(field(value, "state")?)? == "absent" {
            if declared.required() {
                return Ok(Some(FailureCode::OutputMissing));
            }
            outputs.push((port.to_string(), absent()?));
            return Ok(None);
        }
        let value = self.value(value).await?;
        let artifact = match PreparedArtifact::new(
            &scope.executable,
            ArtifactInput {
                producer: ArtifactProducer::NodeOutput {
                    invocation_id: *invocation,
                    port: port.clone(),
                },
                value_type: declared.value_type(),
                value: &value,
                input_artifact_ids: parents.clone(),
                security_labels: (*influence).clone(),
                accepted_at: *now,
            },
            &runtime.config.limits,
        ) {
            Ok(value) => value,
            Err(error) => return Ok(Some(error.code(crate::failure::FailureBoundary::Output))),
        };
        outputs.push((
            port.to_string(),
            present(artifact.metadata().artifact_id())?,
        ));
        artifacts.push(artifact);
        Ok(None)
    }

    async fn value(&self, value: &Value) -> Result<Value, RuntimeError> {
        let Self { runtime, scope, .. } = *self;
        let value = if let Some(value) = map(value)?.get("value") {
            value.clone()
        } else {
            let id = entry(value)?.ok_or_else(err)?;
            let reader = runtime.artifact_reader();
            match proposed(&reader, &scope.context, id) {
                Some(value) => value?,
                None => reader.read(&scope.context, id).await?,
            }
            .value
        };
        Ok(value)
    }

    async fn postconditions(
        &self,
        values: &Value,
        influence: &SecurityLabels,
    ) -> Result<crate::influence::InfluencedEvaluation, RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            record,
            ..
        } = *self;
        let mut frame = frame(
            runtime,
            lease,
            scope,
            Some((&record.payload, &node.fields().inputs)),
            Some((values, &node.fields().outputs)),
        )
        .await?;
        frame.influence.base = influence.clone();
        let post = frame.evaluate(
            &scope.executable,
            &scope.site,
            &ExpressionSite::NodePostconditions(node.id().clone()),
        )?;
        Ok(post)
    }

    async fn reject(
        &self,
        error: RuntimeFailure,
        influence: SecurityLabels,
    ) -> Result<(), RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            record,
            ..
        } = *self;
        let diagnostic = contract_diagnostic(
            runtime,
            DiagnosticSite {
                scope,
                node: Some(node),
                site: "postconditions",
                revision: record.revision,
            },
            &error,
            &influence,
        )?;
        if matches!(node.fields().operation, Operation::Mcp { .. }) {
            commit(
                runtime,
                lease,
                format!("contract:{}:{}", record.key.id, record.revision),
                vec![diagnostic],
                None,
            )
            .await?;
            return Err(error.into());
        }
        finish_node(
            runtime,
            lease,
            record,
            NodeCompletion::Failed(error),
            influence,
            vec![diagnostic],
        )
        .await
    }

    async fn rebuild(
        &self,
        prepared: Prepared,
        influence: &SecurityLabels,
    ) -> Result<Publication, RuntimeError> {
        let Prepared { outputs, artifacts } = prepared;
        let runtime = self.runtime;
        // Rebuild after the contract to include all additional control influence.
        let mut writes = Vec::new();
        let mut final_outputs = Vec::new();
        let mut blobs = Vec::with_capacity(artifacts.len());
        for artifact in artifacts {
            let artifact = self.relabel(artifact, influence).await?;
            let port = match artifact.metadata().producer() {
                ArtifactProducer::NodeOutput { port, .. } => port.to_string(),
                _ => return Err(err()),
            };
            final_outputs.push((port, present(artifact.metadata().artifact_id())?));
            writes.push(insert(
                RecordFamily::Artifact,
                artifact.metadata().artifact_id(),
                artifact.metadata().to_value(&runtime.config.limits)?,
                true,
            ));
            blobs.push(artifact);
        }
        append_absent(outputs, &mut final_outputs)?;
        Ok(Publication {
            outputs: final_outputs,
            writes,
            blobs,
        })
    }

    async fn relabel(
        &self,
        artifact: PreparedArtifact,
        influence: &SecurityLabels,
    ) -> Result<PreparedArtifact, RuntimeError> {
        let Self { runtime, scope, .. } = *self;
        let metadata = artifact.metadata();
        let value = metadata.verify_value(artifact.bytes(), &runtime.config.limits)?;
        let artifact = PreparedArtifact::new(
            &scope.executable,
            ArtifactInput {
                producer: metadata.producer().clone(),
                value_type: metadata.value_type(),
                value: &value,
                input_artifact_ids: metadata.input_artifact_ids().to_vec(),
                security_labels: influence.clone(),
                accepted_at: runtime
                    .store
                    .coordinator_time(runtime.clock.now_ms()?)
                    .await?,
            },
            &runtime.config.limits,
        )?;
        Ok(artifact)
    }

    async fn publish(
        &self,
        publication: Publication,
        influence: SecurityLabels,
    ) -> Result<(), RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            record,
            ..
        } = *self;
        let Publication {
            outputs: final_outputs,
            mut writes,
            blobs,
        } = publication;
        let payload = replace(
            &record.payload,
            [
                ("status", Value::Text("succeeded".into())),
                ("reason", Value::Null),
                ("outputs", Value::Map(Map::try_from_entries(final_outputs)?)),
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
        if due(&record.payload, fresh)? || due(&scope.record.payload, fresh)? {
            return finish_failure(runtime, lease, record, FailureCode::Timeout, influence).await;
        }
        writes.push(update(record, payload, true));
        commit_with_blobs(
            runtime,
            lease,
            format!("succeed:{}:{}", record.key.id, record.revision),
            writes,
            None,
            blobs,
        )
        .await
    }
}

fn append_absent(
    outputs: Vec<(String, Value)>,
    final_outputs: &mut Vec<(String, Value)>,
) -> Result<(), RuntimeError> {
    for (port, value) in outputs {
        if entry(&value)?.is_none() {
            final_outputs.push((port, value));
        }
    }
    Ok(())
}
