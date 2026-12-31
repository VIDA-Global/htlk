//! Bind the checkpoint to its original definition and authorize every influence.
use super::*;
use std::collections::BTreeSet;

struct Definition {
    scope_instance_id: ScopeInstanceId,
    local_id: String,
    canonical_path: JsonPointer,
    manifest: Option<InputManifest>,
    guard_ids: BTreeSet<String>,
}

struct Evidence {
    guards: Vec<StoredRecord>,
    bindings: Vec<StoredRecord>,
    attempts: Vec<StoredRecord>,
    responses: Vec<StoredRecord>,
    observations: Vec<StoredRecord>,
    waits: Vec<StoredRecord>,
    child_scope: Option<ScopeInstanceId>,
    child: Option<StoredRecord>,
}

struct AuthorizedNode {
    id: InvocationId,
    record: StoredRecord,
    definition: Definition,
    evidence: Evidence,
    protection: SecurityLabels,
    client_interactions: Vec<Digest>,
}

impl Runtime {
    /// Inspects a node under its immutable outcome and influence boundary.
    ///
    /// # Errors
    /// Returns denial, unknown occurrence or corrupt checkpoint.
    pub async fn inspect_node(
        &self,
        context: &HostContext,
        run: &RunId,
        id: InvocationId,
    ) -> Result<NodeView, RuntimeError> {
        for _ in 0..self.tuning.inspection_attempts {
            let sequence = self.store.run_header(run).await?.sequence;
            let view = self.inspect_node_snapshot(context, run, id).await?;
            if self.store.run_header(run).await?.sequence == sequence {
                return Ok(view);
            }
        }
        Err(RuntimeError::failure(FailureCode::Fenced))
    }

    async fn inspect_node_snapshot(
        &self,
        context: &HostContext,
        run: &RunId,
        id: InvocationId,
    ) -> Result<NodeView, RuntimeError> {
        let record = self
            .store
            .record(run, &key(RecordFamily::Invocation, id))
            .await?;
        let definition = self.node_definition(run, &record).await?;
        let evidence = self.node_evidence(run, id, &record, &definition).await?;
        let protection = labels(&record.payload, &self.config.limits)?;
        let (client_interactions, client_labels) =
            self.store.run_client_metadata(run, Some(id), None).await?;
        let protection = evidence.protect(
            protection.union(&client_labels, &self.config.limits)?,
            &self.config.limits,
        )?;
        self.policy.authorize(
            context,
            Authorization::InspectRun {
                run_id: run,
                labels: &protection,
            },
        )?;
        AuthorizedNode {
            id,
            record,
            definition,
            evidence,
            protection,
            client_interactions,
        }
        .view(&self.config.limits)
    }

    async fn node_definition(
        &self,
        run: &RunId,
        record: &StoredRecord,
    ) -> Result<Definition, RuntimeError> {
        let scope_instance_id: ScopeInstanceId = parsed(&record.payload, "scope_instance_id")?;
        let scope = self
            .store
            .record(run, &key(RecordFamily::Scope, scope_instance_id))
            .await?;
        let local_id = string(&record.payload, "local_id")?;
        let origin = digest(&record.payload, "origin_executable")?;
        let (_, document) = self.source_document(origin).await?;
        definition(
            &record.payload,
            scope_instance_id,
            &scope,
            local_id,
            &document,
            &self.config.limits,
        )
    }

    async fn node_evidence(
        &self,
        run: &RunId,
        id: InvocationId,
        record: &StoredRecord,
        definition: &Definition,
    ) -> Result<Evidence, RuntimeError> {
        let Definition {
            scope_instance_id,
            local_id,
            guard_ids,
            ..
        } = definition;
        let guards = self
            .guard_records(run)
            .await?
            .into_iter()
            .filter(|r| guard_ids.contains(&r.key.id))
            .collect::<Vec<_>>();
        let bindings = self
            .binding_records(run)
            .await?
            .into_iter()
            .filter(|r| {
                r.key
                    .id
                    .starts_with(&format!("{scope_instance_id}:{local_id}:"))
            })
            .collect::<Vec<_>>();
        let (attempts, responses) = self.attempt_evidence(run, id).await?;
        let observations = self.node_observations(run, id).await?;
        let waits = wait_records(self, run)
            .await?
            .into_iter()
            .filter(|r| belongs(r, id))
            .collect();
        let child_scope: Option<ScopeInstanceId> = optional_id(&record.payload, "child_scope")?;
        let child = if let Some(child) = child_scope {
            Some(
                self.store
                    .record(run, &key(RecordFamily::Scope, child))
                    .await?,
            )
        } else {
            None
        };
        Ok(Evidence {
            guards,
            bindings,
            attempts,
            responses,
            observations,
            waits,
            child_scope,
            child,
        })
    }

    async fn attempt_evidence(
        &self,
        run: &RunId,
        id: InvocationId,
    ) -> Result<(Vec<StoredRecord>, Vec<StoredRecord>), RuntimeError> {
        let attempts = self
            .store
            .inspection_records(
                run,
                RecordFamily::Attempt,
                &[
                    "invocation_id",
                    "number",
                    "dispatch_state",
                    "method",
                    "owner_fence",
                    "timeout_ms",
                    "policy_version",
                    "replay_authorized",
                ],
            )
            .await?
            .into_iter()
            .filter(|r| belongs(r, id))
            .collect::<Vec<_>>();
        let attempt_ids = attempts
            .iter()
            .map(|r| r.key.id.clone())
            .collect::<BTreeSet<_>>();
        let responses = self
            .store
            .inspection_records(run, RecordFamily::Response, &["delivery", "failure_code"])
            .await?
            .into_iter()
            .filter(|r| attempt_ids.contains(&r.key.id))
            .collect::<Vec<_>>();
        Ok((attempts, responses))
    }

    async fn node_observations(
        &self,
        run: &RunId,
        id: InvocationId,
    ) -> Result<Vec<StoredRecord>, RuntimeError> {
        let observations = self
            .store
            .inspection_records(
                run,
                RecordFamily::Observation,
                &[
                    "invocation_id",
                    "attempt_id",
                    "failure_code",
                    "decision",
                    "canonical_path",
                    "failure",
                ],
            )
            .await?
            .into_iter()
            .filter(|r| belongs(r, id))
            .collect();
        Ok(observations)
    }
}

fn belongs(r: &StoredRecord, id: InvocationId) -> bool {
    map(&r.payload).ok().and_then(|m| m.get("invocation_id")) == Some(&Value::Text(id.to_string()))
}

fn definition(
    payload: &Value,
    scope_instance_id: ScopeInstanceId,
    scope: &StoredRecord,
    local_id: String,
    document: &CanonicalDocument,
    limits: &cbor::Limits,
) -> Result<Definition, RuntimeError> {
    let definition = digest(&scope.payload, "definition_digest")?;
    let parent = document.fields().scopes.get(&definition).ok_or_else(err)?;
    let index = parent
        .fields()
        .nodes
        .iter()
        .position(|n| n.id().as_str() == local_id)
        .ok_or_else(err)?;
    let canonical_path = JsonPointer::new(&format!("/scopes/{definition}/nodes/{index}"), limits)
        .map_err(RuntimeError::invariant)?;
    let manifest = match field(payload, "input_checkpoint")? {
        Value::Null => None,
        Value::Bytes(bytes) => Some(InputManifest::decode(
            bytes,
            &parent.fields().nodes[index].fields().inputs,
            limits,
        )?),
        _ => return Err(err()),
    };
    let guard_ids = incoming_guards(parent, scope_instance_id, &local_id);
    Ok(Definition {
        scope_instance_id,
        local_id,
        canonical_path,
        manifest,
        guard_ids,
    })
}

fn incoming_guards(
    parent: &htlk_executable::Scope,
    scope_instance_id: ScopeInstanceId,
    local_id: &str,
) -> BTreeSet<String> {
    let mut guard_ids = BTreeSet::from([format!("{scope_instance_id}:node:{local_id}")]);
    for edge in &parent.fields().edges {
        if matches!(edge.destination(),htlk_executable::EdgeDestination::Input{node,..} if node.as_str()==local_id)
        {
            guard_ids.insert(format!("{scope_instance_id}:edge:{}", edge.id()));
        }
    }
    guard_ids
}

impl Evidence {
    fn protect(
        &self,
        mut protection: SecurityLabels,
        limits: &cbor::Limits,
    ) -> Result<SecurityLabels, RuntimeError> {
        let Self {
            guards,
            bindings,
            attempts,
            responses,
            observations,
            waits,
            child,
            ..
        } = self;
        for evidence in guards
            .iter()
            .chain(bindings.iter())
            .chain(attempts.iter())
            .chain(responses.iter())
            .chain(observations.iter())
            .chain(waits.iter())
            .chain(child.iter())
        {
            if map(&evidence.payload)?.get("influence_labels").is_some() {
                protection = protection.union(&labels(&evidence.payload, limits)?, limits)?;
            }
        }
        Ok(protection)
    }

    fn causes(&self, limits: &cbor::Limits) -> Result<Vec<FailureCause>, RuntimeError> {
        let mut causes = Vec::new();
        for guard in &self.guards {
            add_causes(&mut causes, &guard.payload, limits)?;
        }
        for binding in &self.bindings {
            if let Some(Value::Array(failures)) = map(&binding.payload)?.get("failures") {
                for failure in failures {
                    add_causes(&mut causes, failure, limits)?;
                }
            }
        }
        Ok(causes)
    }
}

fn add_causes(
    causes: &mut Vec<FailureCause>,
    payload: &Value,
    limits: &cbor::Limits,
) -> Result<(), RuntimeError> {
    for cause in decode_causes(map(payload)?.get("causes"), limits)? {
        if !causes.contains(&cause) {
            causes.push(cause);
        }
    }
    Ok(())
}

struct Outcome {
    input_hash: Option<Digest>,
    failure: Option<RuntimeFailure>,
    inputs: Option<Value>,
    outputs: Option<Value>,
    reason: Option<String>,
    definition_digest: Digest,
    origin_executable: Digest,
    status: String,
}

fn nullable(record: &StoredRecord, name: &str) -> Result<Option<Value>, RuntimeError> {
    let value = field(&record.payload, name)?;
    Ok(if matches!(value, Value::Null) {
        None
    } else {
        Some(value.clone())
    })
}

fn checkpoint(
    record: &StoredRecord,
    limits: &cbor::Limits,
) -> Result<(Option<Digest>, Option<RuntimeFailure>), RuntimeError> {
    let hash = nullable(record, "input_hash")?
        .map(|v| text(&v)?.parse().map_err(RuntimeError::invariant))
        .transpose()?;
    let failure = nullable(record, "failure")?
        .map(|v| RuntimeFailure::from_value(&v, limits).map_err(RuntimeError::invariant))
        .transpose()?;
    Ok((hash, failure))
}

fn outcome(record: &StoredRecord, limits: &cbor::Limits) -> Result<Outcome, RuntimeError> {
    let (input_hash, failure) = checkpoint(record, limits)?;
    Ok(Outcome {
        input_hash,
        failure,
        definition_digest: digest(&record.payload, "definition_digest")?,
        origin_executable: digest(&record.payload, "origin_executable")?,
        status: string(&record.payload, "status")?,
        reason: nullable(record, "reason")?
            .map(|v| text(&v).map(str::to_owned))
            .transpose()?,
        inputs: nullable(record, "inputs")?,
        outputs: nullable(record, "outputs")?,
    })
}

impl AuthorizedNode {
    fn view(self, limits: &cbor::Limits) -> Result<NodeView, RuntimeError> {
        let record = self.record;
        let definition = self.definition;
        let evidence = self.evidence;
        let outcome = outcome(&record, limits)?;
        let causes = evidence.causes(limits)?;
        let attempts = attempts::views(
            &record,
            evidence.attempts,
            &evidence.responses,
            &evidence.observations,
        )?;
        Ok(NodeView {
            client_interactions: self.client_interactions,
            diagnostics: decisions(
                evidence
                    .observations
                    .into_iter()
                    .filter(|r| map(&r.payload).is_ok_and(|m| m.get("canonical_path").is_some()))
                    .collect(),
            ),
            scope_instance_id: definition.scope_instance_id,
            local_id: definition.local_id,
            canonical_path: definition.canonical_path,
            input_manifest: definition.manifest,
            labels: self.protection,
            limits: optional_limits(&record.payload, limits)?,
            deadline_ms: optional_number(&record.payload, "deadline_ms")?,
            child_scope: evidence.child_scope,
            iteration: iteration(&record.payload)?,
            next: map(&record.payload)?
                .get("next")
                .filter(|v| !matches!(v, Value::Null))
                .cloned(),
            carried: evidence
                .child
                .as_ref()
                .and_then(|c| map(&c.payload).ok()?.get("carried").cloned()),
            guards: decisions(evidence.guards),
            bindings: decisions(evidence.bindings),
            attempts,
            waits: evidence
                .waits
                .iter()
                .map(wait_view)
                .collect::<Result<Vec<_>, _>>()?,
            causes,
            invocation_id: self.id,
            input_hash: outcome.input_hash,
            failure: outcome.failure,
            inputs: outcome.inputs,
            outputs: outcome.outputs,
            reason: outcome.reason,
            definition_digest: outcome.definition_digest,
            origin_executable: outcome.origin_executable,
            status: outcome.status,
        })
    }
}
