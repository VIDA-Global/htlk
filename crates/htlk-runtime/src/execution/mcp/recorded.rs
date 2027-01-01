//! Reconcile confirmed delivery, protected normalization and output acceptance.
use super::*;

struct Recorded<'a> {
    call: &'a Call<'a>,
    attempt: &'a StoredRecord,
    response: StoredRecord,
    record: StoredRecord,
    delivery: McpDelivery,
    policy: McpPolicy,
}

impl Call<'_> {
    pub(super) async fn recorded(
        &self,
        attempt_id: &str,
        attempt: &StoredRecord,
        mut policy: McpPolicy,
    ) -> Result<bool, RuntimeError> {
        self.verify_replay(attempt, &mut policy)?;
        let response = self.saved_response(attempt_id).await?;
        let delivery = self.delivery(&response)?;
        self.release_recorded(attempt_id, attempt, response, delivery, policy)
            .await
    }

    async fn release_recorded(
        &self,
        attempt_id: &str,
        attempt: &StoredRecord,
        response: StoredRecord,
        delivery: McpDelivery,
        policy: McpPolicy,
    ) -> Result<bool, RuntimeError> {
        let Call { runtime, lease, .. } = *self;
        // Persist the response independently of reservation revisions.
        // An extension can adopt accounting ancestors while a reply is
        // arriving. A local CAS retry must never discard that reply or
        // turn it back into a possibly-sent external request.
        if delivery != McpDelivery::PossiblySent {
            let writes = release(runtime, lease, attempt_id).await?;
            if !writes.is_empty() {
                let command = format!("release:{attempt_id}");
                if let Some(sequence) = self.fold_sequence(delivery) {
                    // Only the local tail of a durably answered tool may be drafted.
                    // There is no path to dispatch or retry inside this future.
                    let tail = async {
                        step::commit(runtime, lease, command.clone(), writes.clone(), None).await?;
                        self.finish_recorded(attempt, response, delivery, policy)
                            .await
                    };
                    if step::fold_response(runtime, lease, self.scope, sequence, Box::pin(tail))
                        .await?
                    {
                        return Ok(true);
                    }
                }
                step::commit(runtime, lease, command, writes, None).await?;
                return Ok(true);
            }
        }
        self.finish_recorded(attempt, response, delivery, policy)
            .await
    }

    async fn saved_response(&self, attempt_id: &str) -> Result<StoredRecord, RuntimeError> {
        let response = self
            .runtime
            .store
            .record(
                self.lease.run_id(),
                &key(RecordFamily::Response, attempt_id),
            )
            .await?;
        Ok(response)
    }

    fn fold_sequence(&self, delivery: McpDelivery) -> Option<i64> {
        if delivery == McpDelivery::ResponseReceived
                    && matches!(self.binding.kind(), McpBindingKind::Tool { .. })
                    // A predicate can block or terminate the worker. Its input
                    // normalization must already be durable when it starts.
                    && matches!(
                        self.node.fields().postconditions.kind(),
                        htlk_executable::ExpressionKind::Literal(
                            htlk_executable::ScalarLiteral::Boolean(true)
                        )
                    )
        {
            self.response_sequence
        } else {
            None
        }
    }

    async fn finish_recorded(
        &self,
        attempt: &StoredRecord,
        response: StoredRecord,
        delivery: McpDelivery,
        mut policy: McpPolicy,
    ) -> Result<bool, RuntimeError> {
        let Call { runtime, record, .. } = *self;
        policy.replay_safe |= delivery == McpDelivery::NotSent;
        let mut protected = record.clone();
        let influence = influence(runtime, record, &response, &policy)?;
        protected.payload = replace(
            &record.payload,
            [(
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            )],
        )?;
        Recorded {
            call: self,
            attempt,
            response,
            record: protected,
            delivery,
            policy,
        }
        .process()
        .await
    }

    fn delivery(&self, response: &StoredRecord) -> Result<McpDelivery, RuntimeError> {
        let delivery =
            McpDelivery::parse(&string(&response.payload, "delivery")?).ok_or_else(err)?;
        protocol_error(&response.payload, &self.runtime.config.limits)?;
        Ok(delivery)
    }

    fn verify_replay(
        &self,
        attempt: &StoredRecord,
        policy: &mut McpPolicy,
    ) -> Result<(), RuntimeError> {
        let Call {
            runtime,
            binding,
            invocation,
            ..
        } = *self;
        if !policy.replay_safe
            && runtime.mcp.is_some()
            && let Ok((verified, _)) = deduplication(
                runtime,
                binding,
                invocation,
                field(&attempt.payload, "params")?,
            )
            && verified != Value::Null
            && verified == *field(&attempt.payload, "deduplication")?
        {
            policy.replay_safe = true;
        }
        Ok(())
    }
}

fn influence(
    runtime: &Runtime,
    record: &StoredRecord,
    response: &StoredRecord,
    policy: &McpPolicy,
) -> Result<SecurityLabels, RuntimeError> {
    let influence = labels(&record.payload, &runtime.config.limits)?
        .union(
            &labels(&response.payload, &runtime.config.limits)?,
            &runtime.config.limits,
        )?
        .union(&policy.result_labels, &runtime.config.limits)?;
    Ok(influence)
}

impl Recorded<'_> {
    async fn fail(&self, code: FailureCode) -> Result<bool, RuntimeError> {
        if step::drafting() {
            return Ok(false);
        }
        FailedAttempt {
            record: &self.record,
            attempt: self.attempt,
            policy: &self.policy,
            code,
        }
        .resolve(self.call.runtime, self.call.lease, self.call.node)
        .await
    }

    fn failure(&self) -> Result<Option<FailureCode>, RuntimeError> {
        let Self {
            response,
            delivery,
            policy,
            ..
        } = self;
        if let Some(Value::Text(code)) = map(&response.payload)?.get("failure_code") {
            let observed = map(&response.payload)?
                .get("observed_failure_code")
                .unwrap_or(&Value::Null)
                .clone();
            let code: FailureCode = if let Value::Text(observed) = observed {
                observed.parse().map_err(RuntimeError::invariant)?
            } else {
                code.parse().map_err(RuntimeError::invariant)?
            };
            let code = if *delivery == McpDelivery::PossiblySent && !policy.replay_safe {
                FailureCode::EffectUncertain
            } else {
                code
            };
            return Ok(Some(code));
        }
        Ok(None)
    }

    fn raw(&self) -> Result<&[u8], RuntimeError> {
        let Self { response, attempt, .. } = self;
        let Call { runtime, binding, .. } = *self.call;
        let Value::Bytes(raw) = field(&response.payload, "raw")? else {
            return Err(err());
        };
        if digest(&response.payload, "raw_digest")? != htlk_executable::digest::hash_bytes(raw) {
            return Err(RuntimeError::failure(FailureCode::Digest));
        }
        if field(&attempt.payload, "result_policy")?
            != &result_policy_value(binding, &runtime.config.limits)?
        {
            return Err(RuntimeError::failure(FailureCode::Digest));
        }
        Ok(raw)
    }

    async fn process(&self) -> Result<bool, RuntimeError> {
        if let Some(code) = self.failure()? {
            return self.fail(code).await;
        }
        let raw = self.raw()?;
        let Call {
            runtime, scope, binding, ..
        } = *self.call;
        if matches!(binding.kind(), McpBindingKind::Tool { .. }) {
            return self.tool(raw).await;
        }
        match normalize(runtime, scope, binding, raw, &self.attempt.payload).await {
            Ok(result) => self.accept(result).await,
            Err(error) => self.fail(error.code()).await,
        }
    }

    async fn observation(&self, evidence_id: &str) -> Result<Option<StoredRecord>, RuntimeError> {
        let Call { runtime, lease, .. } = *self.call;
        let saved = match runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Observation, evidence_id))
            .await
        {
            Ok(record) => Some(record),
            Err(crate::store::StoreError::Missing) => None,
            Err(error) => return Err(error.into()),
        };
        Ok(saved)
    }

    async fn tool(&self, raw: &[u8]) -> Result<bool, RuntimeError> {
        let attempt = self.attempt;
        let Call {
            runtime,
            scope,
            binding,
            invocation,
            ..
        } = *self.call;
        let attempt_id: AttemptId = attempt.key.id.parse().map_err(RuntimeError::invariant)?;
        let evidence_id = evidence::record_id(&attempt.key.id);
        let saved = self.observation(&evidence_id).await?;
        let raw_digest = digest(&self.response.payload, "raw_digest")?;
        let observation = evidence::Observation {
            identity: (invocation, attempt_id),
            binding,
            raw_digest,
            delivery: self.delivery,
        };
        if let Some(code) = observation.saved_failure(saved.as_ref(), &runtime.config.limits)? {
            return self.fail(code).await;
        }
        let assessed = evidence::assess(runtime, &scope.executable, binding, raw);
        if saved.is_some()
            && let Err(error) = &assessed
        {
            return self.fail(error.code()).await;
        }
        let evidence = observation.record_value(
            assessed.as_ref(),
            &labels(&self.record.payload, &runtime.config.limits)?,
            &runtime.config.limits,
        )?;
        self.reconcile(saved, attempt_id, evidence_id, evidence, assessed)
            .await
    }

    async fn reconcile(
        &self,
        saved: Option<StoredRecord>,
        attempt_id: AttemptId,
        evidence_id: String,
        evidence: Value,
        assessed: Result<crate::NormalizedToolResult, crate::ToolNormalizationError>,
    ) -> Result<bool, RuntimeError> {
        let Call { runtime, lease, .. } = *self.call;
        if let Some(saved) = &saved {
            if field(&saved.payload, "normalization_digest")?
                != field(&evidence, "normalization_digest")?
            {
                return Err(RuntimeError::failure(FailureCode::Digest));
            }
        } else {
            step::commit(
                runtime,
                lease,
                format!("normalize:{attempt_id}"),
                vec![insert(
                    RecordFamily::Observation,
                    evidence_id,
                    evidence,
                    true,
                )],
                None,
            )
            .await?;
            if !step::drafting() {
                return Ok(true);
            }
        }
        self.accept_normalized(assessed).await
    }

    async fn accept_normalized(
        &self,
        assessed: Result<crate::NormalizedToolResult, crate::ToolNormalizationError>,
    ) -> Result<bool, RuntimeError> {
        let runtime = self.call.runtime;
        let result = match assessed {
            Ok(result) => result,
            Err(error) => return self.fail(error.code()).await,
        };
        if let Some(failure) = result.failure() {
            return self.fail(failure.code()).await;
        }
        let value = result
            .envelope()
            .to_value(&runtime.config.limits)
            .map_err(|error| RuntimeError::from(crate::ToolNormalizationError::Model(error)))?;
        self.accept(value).await
    }

    async fn accept(&self, result: Value) -> Result<bool, RuntimeError> {
        let Call {
            runtime,
            lease,
            scope,
            node,
            ..
        } = *self.call;
        let record = &self.record;
        let proposed = object([(
            "value",
            object([("state", Value::Text("value".into())), ("value", result)])?,
        )])?;
        let influence = influence(runtime, record, &self.response, &self.policy)?;
        let accepted = step::accept_node(
            runtime,
            lease,
            scope,
            node,
            record,
            OutputProposal {
                values: &proposed,
                influence,
                parents: vec![],
            },
        )
        .await;
        match accepted {
            Ok(()) => Ok(true),
            Err(RuntimeError::Failure(failure)) => self.fail(failure.code()).await,
            Err(error) => Err(error),
        }
    }
}
