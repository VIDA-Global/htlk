//! Authorized input replies, exact digest reconciliation and protected writes.
use super::*;
use crate::{identity::ValueDigest, records::SecurityLabels};

impl Runtime {
    /// Submits an authenticated typed reply to an explicit input wait. Exact-action
    /// approval waits are resolved only by the separate approval API.
    ///
    /// # Errors
    /// Returns policy/purpose/type/deadline/key conflicts or unavailable ownership.
    pub async fn submit_reply(
        &self,
        context: &HostContext,
        wait_id: WaitId,
        value: Value,
        idempotency_key: &str,
    ) -> Result<ReplyReceipt, RuntimeError> {
        let (command, wait) = self
            .prepare_reply(context, wait_id, value, idempotency_key)
            .await?;
        self.resolve_reply(wait_id, &wait, command).await
    }

    /// Look up a retained receipt for the original principal, input wait, value
    /// and key under current reply authority. Never submits, wakes or leases.
    /// `None` is missing evidence, not proof of non-delivery, even after expiry.
    ///
    /// # Errors
    /// Returns wait, policy, input, key conflict, receipt or storage errors.
    pub async fn reconcile_reply(
        &self,
        context: &HostContext,
        wait_id: WaitId,
        value: Value,
        idempotency_key: &str,
    ) -> Result<Option<ReplyReceipt>, RuntimeError> {
        let (command, _) = self
            .prepare_reply(context, wait_id, value, idempotency_key)
            .await?;
        command.retained_wait(self).await
    }

    async fn prepare_reply(
        &self,
        context: &HostContext,
        wait_id: WaitId,
        value: Value,
        idempotency_key: &str,
    ) -> Result<(Command, StoredRecord), RuntimeError> {
        let (run, wait) = self
            .store
            .find_record(RecordFamily::Wait, &wait_id.to_string())
            .await?;
        if string(&wait.payload, "purpose")? != "input" {
            return Err(RuntimeError::failure(FailureCode::Policy));
        }
        authorize_reply(self, context, &run, &wait, wait_id).await?;
        if idempotency_key.is_empty() {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let digest = host_request_digest(
            context.principal(),
            "submit_reply",
            &wait_id.to_string(),
            &value,
            &self.config.limits,
        )
        .map_err(RuntimeError::invalid_input)?;
        let command = Command {
            run,
            context: context.clone(),
            method: "submit_reply".into(),
            target: wait_id.to_string(),
            key: idempotency_key.into(),
            digest,
            operation: Operation::Reply { wait: wait_id, value },
        };
        Ok((command, wait))
    }

    async fn resolve_reply(
        &self,
        wait_id: WaitId,
        wait: &StoredRecord,
        command: Command,
    ) -> Result<ReplyReceipt, RuntimeError> {
        if let Some(receipt) = command.retained_wait(self).await? {
            return Ok(receipt);
        }
        if string(&wait.payload, "state")? == "accepted" {
            check_replay(self, wait, &command)?;
            return Ok(ReplyReceipt {
                wait_id,
                disposition: "accepted".into(),
            });
        }
        if record_terminal_wait(&wait.payload)? {
            return Err(closed(wait)?);
        }
        check_time(self, wait).await?;
        command.route_wait(self, wait_id).await
    }
}

fn check_replay(
    runtime: &Runtime,
    wait: &StoredRecord,
    command: &Command,
) -> Result<(), RuntimeError> {
    let Operation::Reply { value, .. } = &command.operation else {
        return Err(err());
    };
    check_digest(wait, reply_digest(runtime, wait, value)?)
}

fn closed(record: &StoredRecord) -> Result<RuntimeError, RuntimeError> {
    Ok(RuntimeError::failure(
        if string(&record.payload, "state")? == "expired" {
            FailureCode::WaitExpired
        } else {
            FailureCode::Cancelled
        },
    ))
}

fn check_digest(wait: &StoredRecord, digest: ValueDigest) -> Result<(), RuntimeError> {
    if string(&wait.payload, "accepted_reply_digest")? != digest.to_string() {
        return Err(RuntimeError::failure(FailureCode::IdempotencyConflict));
    }
    Ok(())
}

fn response_type(runtime: &Runtime, record: &StoredRecord) -> Result<ValueType, RuntimeError> {
    let ty = ValueType::from_value(
        field(&record.payload, "response_type")?,
        TypeContext::Value,
        &runtime.config.limits,
    )
    .map_err(RuntimeError::invariant)?;
    Ok(ty)
}

fn reply_digest(
    runtime: &Runtime,
    record: &StoredRecord,
    value: &Value,
) -> Result<ValueDigest, RuntimeError> {
    ValueDigest::new(
        &response_type(runtime, record)?,
        value,
        &runtime.config.limits,
    )
    .map_err(RuntimeError::invariant)
}

pub(in crate::execution) async fn reply_writes(
    runtime: &Runtime,
    lease: &RunLease,
    command: &Command,
    id: WaitId,
    value: &Value,
) -> Result<(Value, Vec<RecordWrite>), RuntimeError> {
    let record = authorized(runtime, lease, command, id).await?;
    if let Some(response) = recorded(runtime, command).await? {
        return Ok((response, vec![]));
    }
    let (encoded, digest) = encode_reply(runtime, &record, value)?;
    let response = object([("disposition", Value::Text("accepted".into()))])?;
    if string(&record.payload, "state")? == "accepted" {
        check_digest(&record, digest)?;
        return Ok((response, vec![]));
    }
    validate(runtime, lease, &record, value).await?;
    let reply = Reply {
        runtime,
        command,
        record,
        response,
        encoded,
        digest,
    };
    reply.writes(lease, id, value).await
}

fn encode_reply(
    runtime: &Runtime,
    record: &StoredRecord,
    value: &Value,
) -> Result<(Vec<u8>, ValueDigest), RuntimeError> {
    let encoded = cbor::encode(value, &runtime.config.limits)?;
    Ok((encoded, reply_digest(runtime, record, value)?))
}

async fn authorized(
    runtime: &Runtime,
    lease: &RunLease,
    command: &Command,
    id: WaitId,
) -> Result<StoredRecord, RuntimeError> {
    let record = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Wait, id))
        .await?;
    if string(&record.payload, "purpose")? != "input" {
        return Err(RuntimeError::failure(FailureCode::Policy));
    }
    authorize_reply(runtime, &command.context, lease.run_id(), &record, id).await?;
    Ok(record)
}

async fn validate(
    runtime: &Runtime,
    lease: &RunLease,
    record: &StoredRecord,
    value: &Value,
) -> Result<(), RuntimeError> {
    let header = runtime.store.run_header(lease.run_id()).await?;
    if header.status.is_terminal() || record.final_record {
        return Err(closed(record)?);
    }
    let scope = owner(runtime, lease.run_id(), record).await?;
    let executable = runtime.admitted(digest_value(&scope.payload)?).await?;
    let ty = response_type(runtime, record)?;
    crate::validate_typed_value(
        value,
        &ty,
        Some(executable.schemas()),
        &runtime.config.limits,
        &executable.policy().fields().evaluator_limits,
    )
    .map_err(RuntimeError::invalid_input)?;
    check_time(runtime, record).await
}

async fn owner(
    runtime: &Runtime,
    run: &RunId,
    record: &StoredRecord,
) -> Result<StoredRecord, RuntimeError> {
    let scope = runtime
        .store
        .record(
            run,
            &key(
                RecordFamily::Scope,
                string(&record.payload, "scope_instance_id")?,
            ),
        )
        .await?;
    Ok(scope)
}

async fn check_time(runtime: &Runtime, record: &StoredRecord) -> Result<(), RuntimeError> {
    if expired(runtime, record).await? {
        return Err(RuntimeError::failure(FailureCode::WaitExpired));
    }
    Ok(())
}

struct Reply<'a> {
    runtime: &'a Runtime,
    command: &'a Command,
    record: StoredRecord,
    response: Value,
    encoded: Vec<u8>,
    digest: ValueDigest,
}

impl Reply<'_> {
    async fn writes(
        self,
        lease: &RunLease,
        id: WaitId,
        value: &Value,
    ) -> Result<(Value, Vec<RecordWrite>), RuntimeError> {
        let Self {
            runtime,
            command,
            record,
            response,
            encoded,
            digest,
        } = self;
        let reply_labels =
            runtime
                .policy
                .reply_labels(&command.context, lease.run_id(), id, value)?;
        let protection = labels(&record.payload, &runtime.config.limits)?
            .union(&reply_labels, &runtime.config.limits)?;
        let invocation = wait_invocation(runtime, lease, &record).await?;
        if invocation.final_record {
            return Err(RuntimeError::failure(FailureCode::Cancelled));
        }
        let influence = labels(&invocation.payload, &runtime.config.limits)?
            .union(&protection, &runtime.config.limits)?;
        let payload = accepted(
            runtime,
            command,
            &record,
            (digest, encoded),
            protection,
            reply_labels,
        )?;
        let updated = resume(runtime, &invocation, influence)?;
        Ok((
            response.clone(),
            vec![
                update(&record, payload, true),
                updated,
                receipt(runtime, command, response)?,
            ],
        ))
    }
}

fn accepted(
    runtime: &Runtime,
    command: &Command,
    record: &StoredRecord,
    (digest, encoded): (ValueDigest, Vec<u8>),
    protection: SecurityLabels,
    reply_labels: SecurityLabels,
) -> Result<Value, RuntimeError> {
    let payload = replace(
        &record.payload,
        [
            ("state", Value::Text("accepted".into())),
            ("accepted_reply_digest", Value::Text(digest.to_string())),
            ("reply_value", Value::Bytes(encoded)),
            (
                "influence_labels",
                protection.to_value(&runtime.config.limits)?,
            ),
            (
                "reply_labels",
                reply_labels.to_value(&runtime.config.limits)?,
            ),
            (
                "reply_principal",
                Value::Text(command.context.principal().into()),
            ),
        ],
    )?;
    Ok(payload)
}

fn resume(
    runtime: &Runtime,
    invocation: &StoredRecord,
    influence: SecurityLabels,
) -> Result<RecordWrite, RuntimeError> {
    Ok(update(
        invocation,
        replace(
            &invocation.payload,
            [
                (
                    "influence_labels",
                    influence.to_value(&runtime.config.limits)?,
                ),
                ("reason", Value::Text("reply_received".into())),
            ],
        )?,
        false,
    ))
}

async fn authorize_reply(
    runtime: &Runtime,
    context: &HostContext,
    run: &RunId,
    wait: &StoredRecord,
    id: WaitId,
) -> Result<(), RuntimeError> {
    let (authority, version, requester) = routing(runtime, run, wait).await?;
    let topic = string(&wait.payload, "topic")?;
    let protection = labels(&wait.payload, &runtime.config.limits)?;
    runtime.policy.authorize(
        context,
        Authorization::SubmitReply {
            run_id: run,
            wait_id: id,
            authority: &authority,
            policy_version: &version,
            requesting_principal: &requester,
            topic: &topic,
            labels: &protection,
        },
    )?;
    Ok(())
}

async fn routing(
    runtime: &Runtime,
    run: &RunId,
    wait: &StoredRecord,
) -> Result<(String, String, String), RuntimeError> {
    let (authority, version, requester) =
        if let Some(policy) = map(&wait.payload)?.get("authorization_policy") {
            (
                string(policy, "authority")?,
                string(policy, "version")?,
                string(policy, "requester")?,
            )
        } else {
            // Earlier immutable receipts remain inspectable without their old native
            // implementation. Current host policy may explicitly reject legacy routing.
            let scope = owner(runtime, run, wait).await?;
            (
                "host".into(),
                "legacy".into(),
                string(&scope.payload, "principal")?,
            )
        };
    Ok((authority, version, requester))
}

fn digest_value(value: &Value) -> Result<Digest, RuntimeError> {
    digest(value, "origin_executable")
}

fn record_terminal_wait(value: &Value) -> Result<bool, RuntimeError> {
    Ok(matches!(
        string(value, "state")?.as_str(),
        "cancelled" | "expired"
    ))
}
