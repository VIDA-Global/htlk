//! Recheck the frozen action before negotiation and again before durable send.
use super::*;
use crate::execution::processing;
#[cfg(all(test, feature = "sqlite"))]
mod tests;
use crate::failure::RuntimeFailure;
use crate::mcp::{McpConnection, McpGraphAttempt};

struct Dispatch<'a> {
    call: &'a Call<'a>,
    settings: Settings,
    attempt: StoredRecord,
    attempt_id: String,
    influence: SecurityLabels,
}

struct SendPlan {
    policy: McpPolicy,
    protocol_key: Option<String>,
    timeout: u64,
    graph_attempt: McpGraphAttempt,
}

impl Call<'_> {
    pub(super) async fn dispatch(&self, settings: Settings) -> Result<bool, RuntimeError> {
        processing::check()?;
        let Call {
            runtime,
            lease,
            record,
            binding,
            ..
        } = *self;
        let attempt_id = string(&record.payload, "attempt_id")?;
        require_result_policy(binding, &settings.policy)?;
        let attempt = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Attempt, &attempt_id))
            .await?;
        let influence = labels(&record.payload, &runtime.config.limits)?;
        let dispatch = Dispatch {
            call: self,
            settings,
            attempt,
            attempt_id,
            influence,
        };
        dispatch.verify().await?;
        if let Some(progress) = dispatch.gate(&dispatch.settings.policy).await? {
            return Ok(progress);
        }
        dispatch.connect().await
    }
}

impl Dispatch<'_> {
    async fn verify(&self) -> Result<(), RuntimeError> {
        let attempt = &self.attempt;
        let Call {
            runtime,
            scope,
            binding,
            record,
            ..
        } = *self.call;
        let (expected_method, expected_params, expected_uri) =
            request(runtime, scope, binding, record).await?;
        if expected_method != string(&attempt.payload, "method")?
            || expected_params != *field(&attempt.payload, "params")?
            || self.settings.parameters != expected_params
            || expected_uri.map_or(Value::Null, Value::Text)
                != *field(&attempt.payload, "requested_uri")?
        {
            return Err(RuntimeError::failure(FailureCode::Digest));
        }
        Ok(())
    }

    fn encoded(&self) -> Result<&[u8], RuntimeError> {
        let Value::Bytes(encoded) = field(&self.attempt.payload, "encoded_request")? else {
            return Err(err());
        };
        if JsonDocument::from_value(&self.settings.parameters, &self.call.runtime.config.limits)
            .map_err(RuntimeError::invariant)?
            .as_bytes()
            != encoded
        {
            return Err(RuntimeError::failure(FailureCode::Digest));
        }
        Ok(encoded)
    }

    fn authorize(&self) -> Result<(), RuntimeError> {
        let attempt = &self.attempt;
        let parameters = &self.settings.parameters;
        let protection = &self.influence;
        let Call {
            runtime,
            scope,
            binding,
            record,
            invocation,
            ..
        } = *self.call;
        let uri = map(&attempt.payload)?.get("requested_uri").and_then(|v| {
            if let Value::Text(s) = v {
                Some(s.as_str())
            } else {
                None
            }
        });
        let input_hash = digest(&record.payload, "input_hash")?;
        let method = string(&attempt.payload, "method")?;
        let encoded_parameters = self.encoded()?;
        let idempotency_key = map(&attempt.payload)?.get("protocol_key").and_then(|v| {
            if let Value::Text(s) = v {
                Some(s.as_str())
            } else {
                None
            }
        });
        runtime.policy.authorize(
            &scope.context,
            Authorization::DispatchMcp {
                method: &method,
                parameters,
                encoded_parameters,
                idempotency_key,
                binding,
                invocation,
                input_hash,
                labels: protection,
                resource_uri: uri,
            },
        )?;
        Ok(())
    }

    async fn gate(&self, policy: &McpPolicy) -> Result<Option<bool>, RuntimeError> {
        let Call {
            runtime,
            lease,
            scope,
            binding,
            record,
            ..
        } = *self.call;
        self.authorize()?;
        if !crate::execution::approval::gate(runtime, lease, scope, binding, record, policy).await?
        {
            return Ok(Some(
                runtime
                    .store
                    .record(lease.run_id(), &record.key)
                    .await?
                    .revision
                    != record.revision,
            ));
        }
        Ok(None)
    }

    async fn now(&self) -> Result<i64, RuntimeError> {
        let Call { runtime, record, .. } = *self.call;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        if now >= number(&record.payload, "deadline_ms")? {
            return Err(RuntimeError::failure(FailureCode::Timeout));
        }
        Ok(now)
    }

    async fn connect_timeout(&self, token: &McpCancellation) -> Result<u64, RuntimeError> {
        let Call {
            runtime, lease, record, ..
        } = *self.call;
        if token.is_cancelled() {
            return Err(crate::store::StoreError::Fenced.into());
        }
        let latest = runtime.store.record(lease.run_id(), &record.key).await?;
        if latest.final_record {
            return Err(crate::store::StoreError::Terminal.into());
        }
        if latest.revision != record.revision {
            return Err(crate::store::StoreError::Conflict.into());
        }
        let now = self.now().await?;
        let effective = &self.settings.effective;
        let connect_timeout = effective
            .attempt_timeout_ms()
            .ok_or_else(err)?
            .min((number(&record.payload, "deadline_ms")? - now) as u64);
        processing::timeout(connect_timeout)
    }

    async fn connect(&self) -> Result<bool, RuntimeError> {
        let Call {
            runtime,
            lease,
            scope,
            invocation,
            binding,
            ..
        } = *self.call;
        let adapter = runtime
            .mcp
            .as_ref()
            .ok_or_else(|| RuntimeError::failure(FailureCode::McpIdentity))?;
        let cancellation = runtime.mcp_control.attempt(lease, invocation, self.id()?)?;
        let connect_timeout = self.connect_timeout(&cancellation.token).await?;
        let session_context = crate::mcp::McpRunContext {
            run_id: lease.run_id().clone(),
            host: scope.context.clone(),
            fence: lease.fence(),
            cancellation: runtime.mcp_control.lifetime(lease)?,
        };
        let connected = bounded(
            &cancellation.token,
            processing::timeout(connect_timeout)?,
            runtime.config.cancellation_grace_ms,
            adapter.connect(binding, &session_context, &runtime.config.limits),
        )
        .await;
        self.finish_connection(connected, &cancellation.token).await
    }

    async fn finish_connection(
        &self,
        connected: Result<Result<Box<dyn McpConnection + '_>, RuntimeFailure>, McpDelivery>,
        token: &Arc<McpCancellation>,
    ) -> Result<bool, RuntimeError> {
        let runtime = self.call.runtime;
        if token.is_cancelled() {
            if let Ok(Ok(mut connection)) = connected {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(runtime.config.cancellation_grace_ms),
                    connection.close(),
                )
                .await;
            }
            return Err(crate::store::StoreError::Fenced.into());
        }
        let mut connection = match connected {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return self.not_sent(error).await,
            Err(_) => {
                return self
                    .not_sent(RuntimeFailure::new(FailureCode::McpTimeout))
                    .await;
            },
        };
        let result = self.connected(connection.as_mut(), token).await;
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(runtime.config.cancellation_grace_ms),
            connection.close(),
        )
        .await;
        result
    }

    fn id(&self) -> Result<AttemptId, RuntimeError> {
        self.attempt_id.parse().map_err(RuntimeError::invariant)
    }

    async fn not_sent(&self, error: RuntimeFailure) -> Result<bool, RuntimeError> {
        self.writer()
            .record(
                McpOutcome {
                    delivery: McpDelivery::NotSent,
                    result: Err(error),
                },
                None,
                &self.settings.policy,
                self.influence.clone(),
                None,
            )
            .await
    }

    fn writer(&self) -> OutcomeWriter<'_> {
        OutcomeWriter {
            runtime: self.call.runtime,
            lease: self.call.lease,
            attempt: &self.attempt,
        }
    }

    fn policy(&self) -> Result<(McpPolicy, Option<String>), RuntimeError> {
        let Call {
            runtime,
            scope,
            binding,
            invocation,
            ..
        } = *self.call;
        let attempt = &self.attempt;
        let parameters = &self.settings.parameters;
        // No connection negotiation remains after this policy/approval decision.
        let mut policy =
            runtime
                .policy
                .mcp_policy_for_request(&scope.context, binding, parameters)?;
        require_result_policy(binding, &policy)?;
        let (verified, protocol_key) = deduplication(
            runtime,
            binding,
            invocation,
            field(&attempt.payload, "params")?,
        )?;
        if verified != *field(&attempt.payload, "deduplication")? {
            return Err(RuntimeError::failure(FailureCode::Policy));
        }
        policy.replay_safe |= verified != Value::Null;
        Ok((policy, protocol_key))
    }

    async fn connected(
        &self,
        connection: &mut dyn McpConnection,
        token: &Arc<McpCancellation>,
    ) -> Result<bool, RuntimeError> {
        processing::check()?;
        if connection.descriptor().digest() != self.call.binding.descriptor() {
            return self
                .not_sent(RuntimeFailure::new(FailureCode::McpDescriptor))
                .await;
        }
        let (policy, protocol_key) = self.policy()?;
        if let Some(progress) = self.gate(&policy).await? {
            return Ok(progress);
        }
        let now = self.now().await?;
        if token.is_cancelled() {
            return Err(crate::store::StoreError::Fenced.into());
        }
        let Some(plan) = self.reserve(now, policy, protocol_key).await? else {
            return Ok(true);
        };
        self.invoke(connection, token, plan).await
    }

    async fn reserve(
        &self,
        now: i64,
        policy: McpPolicy,
        protocol_key: Option<String>,
    ) -> Result<Option<SendPlan>, RuntimeError> {
        let Call {
            runtime,
            lease,
            scope,
            record,
            ..
        } = *self.call;
        let attempt_id = &self.attempt_id;
        processing::check()?;
        let mut usage = match reserve(runtime, lease, scope, record, attempt_id).await {
            Ok(writes) => writes,
            Err(error) => {
                step::finish_failure(runtime, lease, record, error.code(), self.influence.clone())
                    .await?;
                return Ok(None);
            },
        };
        let dispatch_deadline = self.dispatch_deadline(now)?;
        let graph_attempt = self.reference(dispatch_deadline)?;
        usage.push(self.intent(&policy, dispatch_deadline)?);
        step::commit(
            runtime,
            lease,
            format!("dispatch:{attempt_id}"),
            usage,
            None,
        )
        .await?;
        // A host command or callback can advance the run while this send is in
        // flight. Persist the response against its own authoritative attempt, not
        // the scheduling snapshot that preceded dispatch.
        crate::execution::working::with(|set| set.reset(0));
        let timeout = remaining_timeout(runtime, now, dispatch_deadline).await?;
        Ok(Some(SendPlan {
            policy,
            protocol_key,
            timeout,
            graph_attempt,
        }))
    }

    fn dispatch_deadline(&self, now: i64) -> Result<i64, RuntimeError> {
        let record = self.call.record;
        let effective = &self.settings.effective;
        let node_deadline = number(&record.payload, "deadline_ms")?;
        let timeout = processing::timeout(effective.attempt_timeout_ms().ok_or_else(err)?)?;
        Ok(node_deadline.min(now.saturating_add(i64::try_from(timeout).unwrap_or(i64::MAX))))
    }

    fn reference(&self, dispatch_deadline: i64) -> Result<McpGraphAttempt, RuntimeError> {
        let Call {
            runtime,
            lease,
            scope,
            invocation,
            binding_id,
            ..
        } = *self.call;
        let attempt_id = &self.attempt_id;
        let attempt = &self.attempt;
        let graph_attempt = recovery::attempt_reference(
            crate::mcp::client::McpOperationOrigin {
                run_id: lease.run_id().clone(),
                invocation_id: invocation,
                attempt_id: attempt_id.parse().map_err(RuntimeError::invariant)?,
            },
            scope.executable.fingerprint(),
            binding_id,
            recovery::Dispatch {
                fence: lease.fence(),
                deadline_ms: dispatch_deadline,
            },
            &attempt.payload,
            &runtime.config.limits,
        )?;
        Ok(graph_attempt)
    }

    fn intent(
        &self,
        policy: &McpPolicy,
        dispatch_deadline: i64,
    ) -> Result<crate::store::RecordWrite, RuntimeError> {
        let Call {
            runtime, lease, record, ..
        } = *self.call;
        let Self { attempt, influence, .. } = self;
        Ok(update(
            attempt,
            replace(
                &attempt.payload,
                [
                    ("dispatch_state", Value::Text("possibly_sent".into())),
                    ("owner_fence", Value::Integer(lease.fence())),
                    ("dispatch_deadline_ms", Value::Integer(dispatch_deadline)),
                    ("policy_version", Value::Text(policy.policy_version.clone())),
                    ("replay_authorized", Value::Bool(policy.replay_safe)),
                    (
                        "result_labels",
                        policy.result_labels.to_value(&runtime.config.limits)?,
                    ),
                    ("input_hash", field(&record.payload, "input_hash")?.clone()),
                    (
                        "influence_labels",
                        influence.to_value(&runtime.config.limits)?,
                    ),
                    (
                        "approval_wait",
                        if policy.approval_authority.is_some() {
                            map(&record.payload)?
                                .get("approval_wait")
                                .cloned()
                                .unwrap_or(Value::Null)
                        } else {
                            Value::Null
                        },
                    ),
                ],
            )?,
            false,
        ))
    }

    async fn invoke(
        &self,
        connection: &mut dyn McpConnection,
        token: &Arc<McpCancellation>,
        plan: SendPlan,
    ) -> Result<bool, RuntimeError> {
        let Call { runtime, binding, .. } = *self.call;
        let SendPlan {
            policy,
            protocol_key,
            timeout,
            graph_attempt,
        } = plan;
        let dispatch_deadline = graph_attempt.deadline_ms;
        let timeout = processing::timeout(timeout)?;
        if timeout == 0 {
            return self
                .not_sent(RuntimeFailure::new(FailureCode::McpTimeout))
                .await;
        }
        let Self { attempt, influence, .. } = self;
        let outcome = match bounded(
            token,
            timeout,
            runtime.config.cancellation_grace_ms,
            connection.invoke_with_context(
                McpRequest {
                    response_limits: runtime.config.limits.clone(),
                    cancellation: token.clone(),
                    cancellation_grace_ms: runtime.config.cancellation_grace_ms,
                    method: string(&attempt.payload, "method")?,
                    params: field(&attempt.payload, "params")?.clone(),
                    timeout_ms: timeout,
                    max_response_bytes: response_limit(runtime),
                    idempotency_key: protocol_key,
                },
                crate::mcp::McpAttemptContext {
                    origin: graph_attempt.origin.clone(),
                    server: binding
                        .server()
                        .digest(&runtime.config.limits)
                        .map_err(RuntimeError::invariant)?,
                    deadline_ms: dispatch_deadline,
                    labels: influence.union(&policy.result_labels, &runtime.config.limits)?,
                    graph_attempt: Some(Arc::new(graph_attempt)),
                },
            ),
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(delivery) => McpOutcome {
                delivery,
                result: Err(RuntimeFailure::new(FailureCode::McpTimeout)),
            },
        };
        let protocol_error = connection.take_protocol_error();
        self.writer()
            .record(
                outcome,
                protocol_error,
                &policy,
                influence.clone(),
                Some(dispatch_deadline),
            )
            .await
    }
}

// Publishing the intent consumes attempt time. Include both the committed
// watermark and elapsed time during its read, even across a clock rollback.
async fn remaining_timeout(
    runtime: &Runtime,
    started: i64,
    deadline: i64,
) -> Result<u64, RuntimeError> {
    let committed = runtime.store.coordinator_time(started).await?;
    let observed = committed.max(runtime.clock.now_ms()?);
    Ok(u64::try_from(deadline.saturating_sub(observed)).unwrap_or(0))
}
