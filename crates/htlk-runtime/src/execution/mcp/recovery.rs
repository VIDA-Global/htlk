//! Authorized adoption of an already saved graph response, without provider I/O.
#[cfg(all(test, feature = "sqlite"))]
mod tests;
use crate::execution::{mcp, model::*, step::ScopeState};
use crate::{
    HostContext, Runtime, RuntimeError,
    failure::FailureCode,
    identity::{self, AttemptId, InvocationId, ScopeInstanceId},
    mcp::{
        McpDelivery, McpGraphAttempt, McpGraphRecovery, McpSavedGraphResponse,
        client::McpOperationOrigin,
    },
    records::SecurityLabels,
    store::{
        CommitReceipt, GraphResponseCommit, RecordFamily, RunHeader, RunLease, StoreError,
        StoredRecord, Transition, TransitionContext,
    },
};
use htlk_executable::{
    JsonDocument, McpBindingKind, Operation,
    cbor::{self, Limits, Value},
    digest::{Digest, hash_bytes},
};
use std::collections::{BTreeMap, BTreeSet};

fn mismatch() -> RuntimeError {
    RuntimeError::failure(FailureCode::Digest)
}

use crate::VerifiedExecutable;
use htlk_executable::{McpBinding, Node, Scope};
use std::sync::Arc;
pub(super) struct Dispatch {
    pub fence: i64,
    pub deadline_ms: i64,
}
pub(super) fn attempt_reference(
    origin: McpOperationOrigin,
    executable: Digest,
    binding: Digest,
    Dispatch {
        fence: dispatch_fence,
        deadline_ms,
    }: Dispatch,
    attempt: &Value,
    limits: &Limits,
) -> Result<McpGraphAttempt, RuntimeError> {
    let (namespace, _) = origin
        .run_id
        .as_str()
        .strip_prefix("run:")
        .and_then(|id| id.split_once(':'))
        .ok_or_else(mismatch)?;
    let request_digest = identity::hash(
        "graph_mcp_request",
        &[
            field(attempt, "method")?,
            field(attempt, "encoded_request")?,
            field(attempt, "protocol_key")?,
        ],
        limits,
    )
    .map_err(|_| mismatch())?;
    Ok(McpGraphAttempt {
        namespace: namespace.into(),
        origin,
        executable,
        binding,
        request_digest,
        dispatch_fence,
        deadline_ms,
    })
}

impl Runtime {
    /// Submits the exact correlated outcome saved by a trusted host before a
    /// previous graph owner was lost. Acquire a higher [`RunLease`] via
    /// [`crate::store::Store::acquire`] before attaching the run to the scheduler.
    /// Use a short lease so the engine can take over promptly when it expires.
    /// This only persists the response; normal graph processing validates and
    /// publishes outputs. It cannot send a request or create another attempt.
    ///
    /// Exact retries under current authority return the original commit receipt.
    /// A first late submission is rejected without writing to the run or moving
    /// evidence out of host custody. Keep the saved evidence for reconciliation.
    ///
    /// # Errors
    /// Returns denied authority, stale fence, mismatched identity, malformed
    /// response, conflicting evidence, an expired/ineligible attempt, or a store
    /// error. On [`StoreError::CommitUnknown`], reopen the store and resubmit the
    /// same saved response under a current successor lease; never call the provider.
    pub async fn recover_graph_mcp_response(
        &self,
        context: &HostContext,
        lease: &RunLease,
        saved: McpSavedGraphResponse,
    ) -> Result<CommitReceipt, RuntimeError> {
        let records = Records::load(self, lease, &saved.attempt).await?;
        let executable = self
            .admitted(digest(&records.scope.payload, "origin_executable")?)
            .await?;
        let recovery = records.verify(self, lease, &saved.attempt, &executable)?;
        let protection = recovery.authorize(context).await?;
        let response = saved_response(self, saved.outcome, saved.protocol_error)?;
        recovery.commit(context, lease, response, protection).await
    }
}
struct Records {
    header: RunHeader,
    invocation: StoredRecord,
    scope: StoredRecord,
    attempt: StoredRecord,
}
struct Recovery<'a> {
    runtime: &'a Runtime,
    records: &'a Records,
    claimed: &'a McpGraphAttempt,
    executable: &'a Arc<VerifiedExecutable<'static>>,
    binding: &'a McpBinding,
    scope_definition: &'a Scope,
    scope_id: ScopeInstanceId,
    execution_context: HostContext,
    params: &'a Value,
}
impl Records {
    async fn load(
        runtime: &Runtime,
        lease: &RunLease,
        claimed: &McpGraphAttempt,
    ) -> Result<Self, RuntimeError> {
        let origin = &claimed.origin;
        let run = lease.run_id();
        let header = owner(runtime, lease, claimed).await?;
        let invocation = runtime
            .store
            .record(run, &key(RecordFamily::Invocation, origin.invocation_id))
            .await?;
        let attempt = runtime
            .store
            .record(run, &key(RecordFamily::Attempt, origin.attempt_id))
            .await?;
        let scope = runtime
            .store
            .record(
                run,
                &key(
                    RecordFamily::Scope,
                    string(&invocation.payload, "scope_instance_id")?,
                ),
            )
            .await?;
        Ok(Self {
            header,
            invocation,
            scope,
            attempt,
        })
    }
    fn verify<'a>(
        &'a self,
        runtime: &'a Runtime,
        lease: &RunLease,
        claimed: &'a McpGraphAttempt,
        executable: &'a Arc<VerifiedExecutable<'static>>,
    ) -> Result<Recovery<'a>, RuntimeError> {
        let scope = &self.scope;
        let limits = &runtime.config.limits;
        let scope_id: ScopeInstanceId = scope.key.id.parse().map_err(|_| mismatch())?;
        let (scope_definition, node, binding_id, binding) = self.resolve(executable)?;
        let dispatch = self.dispatch()?;
        self.node_identity(scope_id, node, claimed, executable.fingerprint(), limits)?;
        self.attempt_identity(&claimed.origin, limits)?;
        self.request_identity(binding, limits)?;
        self.verify_dispatch(
            claimed,
            executable.fingerprint(),
            binding_id,
            dispatch,
            limits,
        )?;
        let (execution_context, params) = self.successor(lease, claimed.dispatch_fence, limits)?;
        Ok(Recovery {
            runtime,
            records: self,
            claimed,
            executable,
            binding,
            scope_definition,
            scope_id,
            execution_context,
            params,
        })
    }
    fn successor(
        &self,
        lease: &RunLease,
        dispatch_fence: i64,
        limits: &Limits,
    ) -> Result<(HostContext, &Value), RuntimeError> {
        if dispatch_fence <= 0 || lease.fence() <= dispatch_fence {
            return Err(StoreError::Fenced.into());
        }
        let principal = string(&self.scope.payload, "principal")?;
        Ok((HostContext::new(principal, limits)?, self.params(limits)?))
    }
    fn resolve<'a>(
        &self,
        executable: &'a VerifiedExecutable<'_>,
    ) -> Result<(&'a Scope, &'a Node, Digest, &'a McpBinding), RuntimeError> {
        let Self {
            scope, invocation, ..
        } = self;
        let scope_definition = executable
            .document()
            .fields()
            .scopes
            .get(&digest(&scope.payload, "definition_digest")?)
            .ok_or_else(mismatch)?;
        let local_id = string(&invocation.payload, "local_id")?;
        let node = scope_definition
            .fields()
            .nodes
            .iter()
            .find(|node| node.id().as_str() == local_id)
            .ok_or_else(mismatch)?;
        let Operation::Mcp {
            binding: binding_id,
            ..
        } = &node.fields().operation
        else {
            return Err(mismatch());
        };
        let binding = executable
            .document()
            .fields()
            .bindings
            .get(binding_id)
            .ok_or_else(mismatch)?;
        Ok((scope_definition, node, *binding_id, binding))
    }
    fn node_identity(
        &self,
        scope_id: ScopeInstanceId,
        node: &Node,
        claimed: &McpGraphAttempt,
        fingerprint: Digest,
        limits: &Limits,
    ) -> Result<(), RuntimeError> {
        let origin = &claimed.origin;
        let invocation = &self.invocation;
        if InvocationId::new(scope_id, node.id(), limits).map_err(|_| mismatch())?
            != origin.invocation_id
            || digest(&invocation.payload, "origin_executable")? != fingerprint
            || digest(&invocation.payload, "definition_digest")?
                != node.digest(limits).map_err(|_| mismatch())?
        {
            return Err(mismatch());
        }
        Ok(())
    }
    fn attempt_identity(
        &self,
        origin: &McpOperationOrigin,
        limits: &Limits,
    ) -> Result<(), RuntimeError> {
        let attempt = &self.attempt;
        if string(&attempt.payload, "invocation_id")? != origin.invocation_id.to_string()
            || AttemptId::new(
                origin.invocation_id,
                u64::try_from(number(&attempt.payload, "number")?).map_err(|_| mismatch())?,
                limits,
            )
            .map_err(|_| mismatch())?
                != origin.attempt_id
        {
            return Err(mismatch());
        }
        Ok(())
    }
    fn request_identity(&self, binding: &McpBinding, limits: &Limits) -> Result<(), RuntimeError> {
        let Self {
            attempt,
            invocation,
            ..
        } = self;
        if digest(&attempt.payload, "server_digest")?
            != binding.server().digest(limits).map_err(|_| mismatch())?
            || digest(&attempt.payload, "input_hash")? != digest(&invocation.payload, "input_hash")?
        {
            return Err(mismatch());
        }
        Ok(())
    }
    fn params(&self, limits: &Limits) -> Result<&Value, RuntimeError> {
        let attempt = &self.attempt;
        let params = field(&attempt.payload, "params")?;
        let Value::Bytes(encoded) = field(&attempt.payload, "encoded_request")? else {
            return Err(mismatch());
        };
        if JsonDocument::from_value(params, limits)
            .map_err(|_| mismatch())?
            .as_bytes()
            != encoded
        {
            return Err(mismatch());
        }
        Ok(params)
    }
    fn protection(&self, limits: &Limits) -> Result<SecurityLabels, RuntimeError> {
        let Self {
            attempt,
            scope,
            invocation,
            ..
        } = self;
        Ok(labels(&attempt.payload, limits)?
            .union(&labels(&invocation.payload, limits)?, limits)?
            .union(&labels(&scope.payload, limits)?, limits)?
            .union(
                &SecurityLabels::from_value(field(&attempt.payload, "result_labels")?, limits)?,
                limits,
            )?)
    }
    fn dispatch(&self) -> Result<Dispatch, RuntimeError> {
        let attempt = &self.attempt;
        let dispatch_fence = number(&attempt.payload, "owner_fence")?;
        let deadline_ms = number(&attempt.payload, "dispatch_deadline_ms")?;
        Ok(Dispatch {
            fence: dispatch_fence,
            deadline_ms,
        })
    }
    fn verify_dispatch(
        &self,
        claimed: &McpGraphAttempt,
        fingerprint: Digest,
        binding_id: Digest,
        dispatch: Dispatch,
        limits: &Limits,
    ) -> Result<(), RuntimeError> {
        let expected = attempt_reference(
            claimed.origin.clone(),
            fingerprint,
            binding_id,
            dispatch,
            &self.attempt.payload,
            limits,
        )?;
        if claimed != &expected {
            return Err(mismatch());
        }
        Ok(())
    }
}
async fn owner(
    runtime: &Runtime,
    lease: &RunLease,
    claimed: &McpGraphAttempt,
) -> Result<RunHeader, RuntimeError> {
    let origin = &claimed.origin;
    let run = lease.run_id();
    if &origin.run_id != run
        || runtime.store.inspection_position().await?.namespace() != claimed.namespace
    {
        return Err(mismatch());
    }
    let header = runtime.store.run_header(run).await?;
    if header.fence != lease.fence() || header.owner.as_deref() != Some(lease.owner()) {
        return Err(StoreError::Fenced.into());
    }
    Ok(header)
}
impl Recovery<'_> {
    async fn authorize(&self, context: &HostContext) -> Result<SecurityLabels, RuntimeError> {
        let Self {
            runtime,
            claimed,
            binding,
            execution_context,
            params,
            ..
        } = self;
        let origin = &claimed.origin;
        let run = &origin.run_id;
        let limits = &runtime.config.limits;
        let client_labels = runtime
            .store
            .run_client_metadata(run, None, Some(origin.attempt_id))
            .await?
            .1;
        let policy = runtime
            .policy
            .mcp_policy_for_request(execution_context, binding, params)?;
        mcp::require_result_policy(binding, &policy)?;
        let protection = self
            .records
            .protection(limits)?
            .union(&client_labels, limits)?
            .union(&policy.result_labels, limits)?;
        let protection = self.include_response(protection).await?;
        runtime.policy.authorize_graph_mcp_recovery(
            context,
            McpGraphRecovery {
                attempt: claimed,
                original_principal: execution_context.principal(),
                binding,
                labels: &protection,
            },
        )?;
        Ok(protection)
    }
    async fn include_response(
        &self,
        mut protection: SecurityLabels,
    ) -> Result<SecurityLabels, RuntimeError> {
        let runtime = self.runtime;
        let origin = &self.claimed.origin;
        let run = &origin.run_id;
        let limits = &runtime.config.limits;
        let attempt = &self.records.attempt;
        if attempt.final_record {
            let response = runtime
                .store
                .record(run, &key(RecordFamily::Response, origin.attempt_id))
                .await?;
            protection = protection.union(&labels(&response.payload, limits)?, limits)?;
        }
        Ok(protection)
    }
    async fn commit(
        &self,
        context: &HostContext,
        lease: &RunLease,
        response: Value,
        protection: SecurityLabels,
    ) -> Result<CommitReceipt, RuntimeError> {
        let Self {
            runtime, claimed, ..
        } = *self;
        let origin = &claimed.origin;
        let Records {
            attempt, header, ..
        } = self.records;
        let limits = &runtime.config.limits;
        let response_digest = hash_bytes(&cbor::encode(&response, limits)?);
        let first = if attempt.final_record || header.status.is_terminal() {
            None
        } else {
            let deadline = self.eligible().await?;
            let scope = self.scope()?;
            self.check_request(&scope).await?;
            self.check_response(&scope, &response).await?;
            Some((
                deadline,
                self.transition(context, response, response_digest, protection)?,
            ))
        };
        Ok(runtime
            .store
            .commit_graph_response(
                lease,
                GraphResponseCommit {
                    namespace: claimed.namespace.clone(),
                    attempt: origin.attempt_id,
                    response_digest,
                    sequence: header.sequence,
                    first,
                },
                runtime.clock.clone(),
            )
            .await?)
    }
    fn transition(
        &self,
        context: &HostContext,
        response: Value,
        response_digest: Digest,
        protection: SecurityLabels,
    ) -> Result<Transition, RuntimeError> {
        let origin = &self.claimed.origin;
        let Records {
            attempt, header, ..
        } = self.records;
        let limits = &self.runtime.config.limits;
        let response = replace(
            &response,
            [
                ("influence_labels", protection.to_value(limits)?),
                (
                    "host_recovery_digest",
                    Value::Text(response_digest.to_string()),
                ),
            ],
        )?;
        Ok(Transition {
            context: TransitionContext {
                command_id: format!("recover-response:{}", origin.attempt_id),
                actor: context.principal().into(),
                causation: "recover_graph_mcp_response".into(),
                timestamp_ms: 0, // Sampled under the transaction's write authority.
            },
            writes: mcp::response_writes(attempt, response, true)?,
            next_status: None,
            root: None,
            expected_fingerprint: Some(header.fingerprint),
        })
    }
    fn check_dispatch(&self) -> Result<(), RuntimeError> {
        let Records {
            attempt,
            invocation,
            ..
        } = self.records;
        let origin = &self.claimed.origin;
        if string(&attempt.payload, "dispatch_state")? != "possibly_sent"
            || map(&invocation.payload)?.get("attempt_id")
                != Some(&Value::Text(origin.attempt_id.to_string()))
        {
            return Err(StoreError::Conflict.into());
        }
        self.check_protocol()
    }
    fn check_protocol(&self) -> Result<(), RuntimeError> {
        let Records {
            attempt,
            invocation,
            ..
        } = self.records;
        if field(&attempt.payload, "protocol_key")?
            != field(&invocation.payload, "dispatch_protocol_key")?
            || field(&attempt.payload, "deduplication")?
                != field(&invocation.payload, "dispatch_deduplication")?
        {
            return Err(StoreError::Conflict.into());
        }
        Ok(())
    }
    async fn eligible(&self) -> Result<i64, RuntimeError> {
        self.check_dispatch()?;
        let origin = &self.claimed.origin;
        let run = &origin.run_id;
        let Records {
            header,
            invocation,
            scope,
            ..
        } = self.records;
        let reservation = self
            .runtime
            .store
            .record(run, &key(RecordFamily::Reservation, origin.attempt_id))
            .await?;
        if reservation.final_record
            || string(&reservation.payload, "state")? != "outstanding"
            || string(&reservation.payload, "invocation_id")? != origin.invocation_id.to_string()
        {
            return Err(StoreError::Conflict.into());
        }
        let deadline =
            active_deadline(self.runtime, header, invocation.clone(), scope.clone()).await?;
        Ok(self.claimed.deadline_ms.min(deadline))
    }
    fn scope(&self) -> Result<ScopeState, RuntimeError> {
        let Self {
            executable,
            scope_definition,
            scope_id,
            ..
        } = *self;
        let scope = &self.records.scope;
        let scope = ScopeState {
            site: use_site(&scope.payload)?,
            record: scope.clone(),
            definition: scope_definition.clone(),
            executable: executable.clone(),
            id: scope_id,
            context: self.execution_context.clone(),
            nodes: BTreeMap::new(),
        };
        Ok(scope)
    }
    async fn check_request(&self, scope: &ScopeState) -> Result<(), RuntimeError> {
        let Records {
            attempt,
            invocation,
            ..
        } = self.records;
        let Self {
            binding, params, ..
        } = *self;
        let (method, expected_params, uri) =
            mcp::request(self.runtime, scope, binding, invocation).await?;
        if method != string(&attempt.payload, "method")?
            || &expected_params != params
            || uri.map_or(Value::Null, Value::Text) != *field(&attempt.payload, "requested_uri")?
        {
            return Err(mismatch());
        }
        Ok(())
    }
    async fn check_response(
        &self,
        scope: &ScopeState,
        response: &Value,
    ) -> Result<(), RuntimeError> {
        let binding = self.binding;
        let attempt = &self.records.attempt;
        let limits = &self.runtime.config.limits;
        let malformed = || RuntimeError::failure(FailureCode::McpProtocol);
        if let Some(Value::Bytes(raw)) = map(response)?.get("raw") {
            if matches!(binding.kind(), McpBindingKind::Tool { .. }) {
                let document = JsonDocument::new(raw, limits).map_err(|_| malformed())?;
                crate::validate_mcp_tool_result(&document, limits).map_err(|_| malformed())?;
            } else {
                mcp::normalize(self.runtime, scope, binding, raw, &attempt.payload).await?;
            }
        }
        Ok(())
    }
}
fn saved_response(
    runtime: &Runtime,
    outcome: crate::mcp::McpOutcome,
    protocol_error: Option<crate::mcp::client::McpRpcError>,
) -> Result<Value, RuntimeError> {
    let limits = &runtime.config.limits;
    let malformed = || RuntimeError::failure(FailureCode::McpProtocol);
    if outcome.delivery != McpDelivery::ResponseReceived
        || outcome
            .result
            .as_ref()
            .is_ok_and(|raw| raw.len() > mcp::response_limit(runtime))
        || protocol_error.as_ref().is_some_and(|error| {
            outcome.result.is_ok()
                || error.as_bytes().len() > mcp::response_limit(runtime)
                || JsonDocument::new(error.as_bytes(), limits).is_err()
        })
    {
        return Err(malformed());
    }
    mcp::response_payload(runtime, outcome, protocol_error, false)
}
async fn active_deadline(
    runtime: &Runtime,
    header: &RunHeader,
    mut invocation: StoredRecord,
    mut scope: StoredRecord,
) -> Result<i64, RuntimeError> {
    let run = &header.run_id;
    let usage = runtime
        .store
        .record(run, &key(RecordFamily::Usage, "run"))
        .await?;
    let mut deadline = number(&usage.payload, "deadline_ms")?;
    let mut seen = BTreeSet::new();
    loop {
        deadline = ancestry_deadline(&invocation, &scope, &mut seen, deadline)?;
        match map(&scope.payload)?.get("parent_invocation") {
            Some(Value::Text(parent)) => {
                (invocation, scope) = parent_records(runtime, header, parent).await?;
            }
            None | Some(Value::Null) if scope.key.id == header.root_scope.to_string() => {
                return Ok(deadline);
            }
            _ => return Err(mismatch()),
        }
    }
}
fn ancestry_deadline(
    invocation: &StoredRecord,
    scope: &StoredRecord,
    seen: &mut BTreeSet<String>,
    deadline: i64,
) -> Result<i64, RuntimeError> {
    ensure_active(invocation, scope)?;
    if seen.len() >= 1024 || !seen.insert(scope.key.id.clone()) {
        return Err(mismatch());
    }
    Ok(deadline
        .min(number(&invocation.payload, "deadline_ms")?)
        .min(number(&scope.payload, "deadline_ms")?))
}
fn ensure_active(invocation: &StoredRecord, scope: &StoredRecord) -> Result<(), RuntimeError> {
    if invocation.final_record
        || scope.final_record
        || string(&invocation.payload, "status")? != "active"
        || string(&scope.payload, "status")? != "active"
    {
        return Err(StoreError::Terminal.into());
    }
    Ok(())
}
async fn parent_records(
    runtime: &Runtime,
    header: &RunHeader,
    parent: &str,
) -> Result<(StoredRecord, StoredRecord), RuntimeError> {
    let run = &header.run_id;
    let invocation = runtime
        .store
        .record(run, &key(RecordFamily::Invocation, parent))
        .await?;
    let scope = runtime
        .store
        .record(
            run,
            &key(
                RecordFamily::Scope,
                string(&invocation.payload, "scope_instance_id")?,
            ),
        )
        .await?;
    Ok((invocation, scope))
}
