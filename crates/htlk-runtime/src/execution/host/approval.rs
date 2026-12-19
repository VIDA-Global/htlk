//! Exact-action approvals, checked again by the fenced owner.
use super::*;
use crate::records::SecurityLabels;

impl Runtime {
    /// Resolves exact-action policy approval. Ordinary replies cannot call this
    /// disposition path or produce a graph-visible authority Boolean.
    ///
    /// # Errors
    /// Returns purpose/request/generation/deadline conflicts or approver denial.
    pub async fn submit_approval(
        &self,
        context: &HostContext,
        wait_id: WaitId,
        request_digest: Digest,
        allow: bool,
        idempotency_key: &str,
    ) -> Result<ReplyReceipt, RuntimeError> {
        let (command, wait) = self
            .prepare_approval(context, wait_id, request_digest, allow, idempotency_key)
            .await?;
        self.resolve_approval(wait_id, &wait, allow, command).await
    }

    /// Look up a retained decision for this principal, exact approval wait,
    /// action digest, decision and key under current approver authority.
    /// Never submits, wakes or invokes. `None` cannot rule out a prior commit.
    ///
    /// # Errors
    /// Returns wait, policy, input, key conflict, receipt or storage errors.
    pub async fn reconcile_approval(
        &self,
        context: &HostContext,
        wait_id: WaitId,
        request_digest: Digest,
        allow: bool,
        idempotency_key: &str,
    ) -> Result<Option<ReplyReceipt>, RuntimeError> {
        let (command, _) = self
            .prepare_approval(context, wait_id, request_digest, allow, idempotency_key)
            .await?;
        command.retained_wait(self).await
    }

    async fn prepare_approval(
        &self,
        context: &HostContext,
        wait_id: WaitId,
        request_digest: Digest,
        allow: bool,
        idempotency_key: &str,
    ) -> Result<(Command, StoredRecord), RuntimeError> {
        let (run, wait) = self
            .store
            .find_record(RecordFamily::Wait, &wait_id.to_string())
            .await?;
        if string(&wait.payload, "purpose")? != "approval" {
            return Err(RuntimeError::failure(FailureCode::Policy));
        }
        authorize_approval(self, context, &run, &wait, wait_id, request_digest)?;
        if string(&wait.payload, "request_digest")? != request_digest.to_string() {
            return Err(RuntimeError::failure(FailureCode::Policy));
        }
        if idempotency_key.is_empty() {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let args = Value::Array(vec![
            Value::Text(request_digest.to_string()),
            Value::Bool(allow),
        ]);
        let digest = host_request_digest(
            context.principal(),
            "submit_approval",
            &wait_id.to_string(),
            &args,
            &self.config.limits,
        )
        .map_err(RuntimeError::invariant)?;
        let command = Command {
            run,
            context: context.clone(),
            method: "submit_approval".into(),
            target: wait_id.to_string(),
            key: idempotency_key.into(),
            digest,
            operation: Operation::Approval {
                wait: wait_id,
                request: request_digest,
                allow,
            },
        };
        Ok((command, wait))
    }

    async fn resolve_approval(
        &self,
        wait_id: WaitId,
        wait: &StoredRecord,
        allow: bool,
        command: Command,
    ) -> Result<ReplyReceipt, RuntimeError> {
        if let Some(receipt) = command.retained_wait(self).await? {
            return Ok(receipt);
        }
        let state = string(&wait.payload, "state")?;
        if state == "accepted" {
            let decision = decision(allow);
            check_decision(wait, decision)?;
            return Ok(ReplyReceipt {
                wait_id,
                disposition: decision.into(),
            });
        }
        if state != "open" || expired(self, wait).await? {
            return Err(RuntimeError::failure(FailureCode::ApprovalDenied));
        }
        command.route_wait(self, wait_id).await
    }
}

pub(super) fn decision(allow: bool) -> &'static str {
    if allow {
        "allow"
    } else {
        "deny"
    }
}

fn check_decision(wait: &StoredRecord, decision: &str) -> Result<(), RuntimeError> {
    if string(&wait.payload, "decision")? != decision {
        return Err(RuntimeError::failure(FailureCode::IdempotencyConflict));
    }
    Ok(())
}

pub(super) async fn apply(
    runtime: &Runtime,
    lease: &RunLease,
    command: &Command,
    id: WaitId,
    request: Digest,
    allow: bool,
) -> Result<Value, RuntimeError> {
    let wait = approved_wait(runtime, lease, command, id, request).await?;
    let decision = decision(allow);
    let response = object([("disposition", Value::Text(decision.into()))])?;
    if string(&wait.payload, "state")? == "accepted" {
        check_decision(&wait, decision)?;
        return Ok(response);
    }
    let invocation = current(runtime, lease, &wait, id).await?;
    let approval = Approval {
        wait,
        invocation,
        id,
        allow,
    };
    let writes = approval.writes(runtime, lease, command, response.clone())?;
    step::commit(
        runtime,
        lease,
        format!("approval-disposition:{id}"),
        writes,
        None,
    )
    .await?;
    Ok(response)
}

struct Approval {
    wait: StoredRecord,
    invocation: StoredRecord,
    id: WaitId,
    allow: bool,
}

impl Approval {
    fn writes(
        self,
        runtime: &Runtime,
        lease: &RunLease,
        command: &Command,
        response: Value,
    ) -> Result<Vec<RecordWrite>, RuntimeError> {
        let Self {
            wait,
            invocation,
            id,
            allow,
        } = self;
        let decision = decision(allow);
        let disposition_labels = runtime.policy.approval_labels(
            &command.context,
            lease.run_id(),
            id,
            field(&wait.payload, "approval_request")?,
            allow,
        )?;
        let (payload, influence) = disposition(
            runtime,
            command,
            &wait,
            &invocation,
            decision,
            disposition_labels,
        )?;
        let invocation_payload = resolve(runtime, &invocation, &influence, allow)?;
        Ok(vec![
            update(&wait, payload, true),
            update(&invocation, invocation_payload, !allow),
            receipt(runtime, command, response)?,
        ])
    }
}

async fn approved_wait(
    runtime: &Runtime,
    lease: &RunLease,
    command: &Command,
    id: WaitId,
    request: Digest,
) -> Result<StoredRecord, RuntimeError> {
    let wait = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Wait, id))
        .await?;
    authorize_approval(
        runtime,
        &command.context,
        lease.run_id(),
        &wait,
        id,
        request,
    )?;
    if string(&wait.payload, "purpose")? != "approval"
        || string(&wait.payload, "request_digest")? != request.to_string()
    {
        return Err(RuntimeError::failure(FailureCode::Policy));
    }
    Ok(wait)
}

async fn current(
    runtime: &Runtime,
    lease: &RunLease,
    wait: &StoredRecord,
    id: WaitId,
) -> Result<StoredRecord, RuntimeError> {
    let invocation = wait_invocation(runtime, lease, wait).await?;
    if invocation.final_record || string(&invocation.payload, "approval_wait")? != id.to_string() {
        return Err(RuntimeError::failure(FailureCode::Policy));
    }
    let now = runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?;
    if wait.final_record || now >= number(&wait.payload, "expires_at")? {
        return Err(RuntimeError::failure(FailureCode::ApprovalDenied));
    }
    Ok(invocation)
}

fn disposition(
    runtime: &Runtime,
    command: &Command,
    wait: &StoredRecord,
    invocation: &StoredRecord,
    decision: &str,
    disposition_labels: SecurityLabels,
) -> Result<(Value, SecurityLabels), RuntimeError> {
    let protection = labels(&wait.payload, &runtime.config.limits)?
        .union(&disposition_labels, &runtime.config.limits)?;
    let influence = labels(&invocation.payload, &runtime.config.limits)?
        .union(&protection, &runtime.config.limits)?;
    let payload = replace(
        &wait.payload,
        [
            ("state", Value::Text("accepted".into())),
            ("decision", Value::Text(decision.into())),
            ("approver", Value::Text(command.context.principal().into())),
            (
                "influence_labels",
                protection.to_value(&runtime.config.limits)?,
            ),
            (
                "disposition_labels",
                disposition_labels.to_value(&runtime.config.limits)?,
            ),
        ],
    )?;
    Ok((payload, influence))
}

fn resolve(
    runtime: &Runtime,
    invocation: &StoredRecord,
    influence: &SecurityLabels,
    allow: bool,
) -> Result<Value, RuntimeError> {
    let invocation_payload = replace(
        &invocation.payload,
        [
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
            (
                "reason",
                if allow {
                    Value::Text("approval_resolved".into())
                } else {
                    Value::Null
                },
            ),
            (
                "status",
                if allow {
                    field(&invocation.payload, "status")?.clone()
                } else {
                    Value::Text("failed".into())
                },
            ),
            (
                "failure",
                if allow {
                    field(&invocation.payload, "failure")?.clone()
                } else {
                    crate::failure::RuntimeFailure::new(FailureCode::ApprovalDenied)
                        .to_value(&runtime.config.limits)
                        .map_err(RuntimeError::invariant)?
                },
            ),
        ],
    )?;
    Ok(invocation_payload)
}

fn authorize_approval(
    runtime: &Runtime,
    context: &HostContext,
    run: &RunId,
    wait: &StoredRecord,
    id: WaitId,
    digest: Digest,
) -> Result<(), RuntimeError> {
    let request = field(&wait.payload, "approval_request")?;
    let authority = string(request, "authority")?;
    let principal = string(request, "principal")?;
    let protection = labels(&wait.payload, &runtime.config.limits)?;
    runtime.policy.authorize(
        context,
        Authorization::Approve {
            run_id: run,
            wait_id: id,
            request_digest: digest,
            authority: &authority,
            requesting_principal: &principal,
            labels: &protection,
        },
    )?;
    Ok(())
}
