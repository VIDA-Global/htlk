//! Durable MCP attempts, intent-before-send, response-before-acceptance and safe retry.
mod dispatch;
mod normalize;
mod prepare;
mod recorded;
use crate::records::SecurityLabels;
use htlk_executable::digest::Digest;
use normalize::normalize;
mod capacity;
mod failure;
mod outcome;
use capacity::{release, reserve};
use failure::FailedAttempt;
pub(super) use outcome::protocol_error;
use outcome::{OutcomeWriter, response_payload, response_writes};
mod evidence;
#[cfg(all(test, feature = "sqlite"))]
pub(super) use evidence::fixtures::tool as test_tool;
mod recovery;
mod samples;
use super::{
    checkpoint::NodeCompletion,
    model::*,
    step::{self, OutputProposal, ScopeState},
};
use crate::{
    Authorization, Runtime, RuntimeError,
    failure::FailureCode,
    identity::{AttemptId, InvocationId},
    mcp::{McpCancellation, McpDeduplication, McpDelivery, McpOutcome, McpPolicy, McpRequest},
    store::{RecordFamily, RunLease, StoredRecord},
};
pub use evidence::{McpEvidenceKind, McpEvidencePayload, McpEvidenceView};
use htlk_executable::{
    ExecutionLimits, JsonDocument, McpBinding, McpBindingKind, Node, Operation,
    cbor::{Map, Value},
};
pub use samples::{McpInferenceSelection, ProtectedInferenceRevision};
use std::{collections::BTreeSet, sync::Arc};

pub(super) async fn operate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
    response_sequence: Option<i64>,
) -> Result<bool, RuntimeError> {
    match operate_inner(runtime, lease, scope, node, record, response_sequence).await {
        Err(RuntimeError::Failure(failure)) => {
            step::finish_failure(
                runtime,
                lease,
                record,
                failure.code(),
                labels(&record.payload, &runtime.config.limits)?,
            )
            .await?;
            Ok(true)
        },
        result => result,
    }
}

async fn operate_inner(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
    response_sequence: Option<i64>,
) -> Result<bool, RuntimeError> {
    let Operation::Mcp {
        binding: binding_id,
        retry,
    } = &node.fields().operation
    else {
        return Err(err());
    };
    let binding = scope
        .executable
        .document()
        .fields()
        .bindings
        .get(binding_id)
        .ok_or_else(err)?;
    let invocation: InvocationId = record.key.id.parse().map_err(RuntimeError::invariant)?;
    Call {
        response_sequence,
        runtime,
        lease,
        scope,
        node,
        record,
        binding,
        binding_id: *binding_id,
        invocation,
    }
    .advance(retry.max_attempts())
    .await
}

struct Call<'a> {
    response_sequence: Option<i64>,
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    scope: &'a ScopeState,
    node: &'a Node,
    record: &'a StoredRecord,
    binding: &'a McpBinding,
    binding_id: Digest,
    invocation: InvocationId,
}

struct Settings {
    parameters: Value,
    policy: McpPolicy,
    effective: ExecutionLimits,
}

impl Call<'_> {
    async fn settings(&self) -> Result<Settings, RuntimeError> {
        let Call {
            runtime,
            lease,
            record,
            scope,
            binding,
            ..
        } = *self;
        let parameters = if let Some(Value::Text(id)) = map(&record.payload)?.get("attempt_id") {
            field(
                &runtime
                    .store
                    .record(lease.run_id(), &key(RecordFamily::Attempt, id))
                    .await?
                    .payload,
                "params",
            )?
            .clone()
        } else {
            request(runtime, scope, binding, record).await?.1
        };
        let policy = runtime
            .policy
            .mcp_policy_for_request(&scope.context, binding, &parameters)?;
        let effective = ExecutionLimits::from_value(
            field(&record.payload, "effective_limits")?,
            &runtime.config.limits,
        )
        .map_err(RuntimeError::invariant)?;
        Ok(Settings {
            parameters,
            policy,
            effective,
        })
    }

    async fn delayed(&self) -> Result<bool, RuntimeError> {
        let Call { runtime, record, .. } = *self;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        Ok(matches!(map(&record.payload)?.get("retry_at"),Some(Value::Integer(due)) if now < *due))
    }

    async fn advance(&self, max_attempts: u64) -> Result<bool, RuntimeError> {
        let record = self.record;
        let settings = self.settings().await?;
        if self.delayed().await? {
            return Ok(false);
        }
        let Some(Value::Text(attempt_id)) = map(&record.payload)?.get("attempt_id") else {
            return self.prepare(settings, max_attempts).await;
        };
        self.resume(attempt_id, settings).await
    }

    async fn resume(&self, attempt_id: &str, settings: Settings) -> Result<bool, RuntimeError> {
        let Self { runtime, lease, .. } = *self;
        let attempt = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Attempt, attempt_id))
            .await?;
        match string(&attempt.payload, "dispatch_state")?.as_str() {
            "response_recorded" => self.recorded(attempt_id, &attempt, settings.policy).await,
            "possibly_sent" => self.uncertain(&attempt, settings.policy).await,
            "prepared" => self.dispatch(settings).await,
            _ => Err(err()),
        }
    }

    async fn uncertain(
        &self,
        attempt: &StoredRecord,
        mut policy: McpPolicy,
    ) -> Result<bool, RuntimeError> {
        let Call {
            runtime,
            lease,
            node,
            record,
            binding,
            invocation,
            ..
        } = *self;
        if runtime.mcp.is_some()
            && let Ok((verified, _)) = deduplication(
                runtime,
                binding,
                invocation,
                field(&attempt.payload, "params")?,
            )
            && verified == *field(&attempt.payload, "deduplication")?
        {
            policy.replay_safe |= verified != Value::Null;
        }
        let code = if policy.replay_safe {
            FailureCode::McpTransport
        } else {
            FailureCode::EffectUncertain
        };
        FailedAttempt {
            record,
            attempt,
            policy: &policy,
            code,
        }
        .resolve(runtime, lease, node)
        .await
    }
}

pub(super) fn response_limit(runtime: &Runtime) -> usize {
    runtime
        .config
        .limits
        .max_document_bytes
        .min(runtime.store.config().limits.max_document_bytes)
        / 8
}

async fn bounded<F: Future>(
    signal: &McpCancellation,
    timeout: u64,
    grace: u64,
    future: F,
) -> Result<F::Output, McpDelivery> {
    if signal.is_cancelled() {
        return Err(McpDelivery::NotSent);
    }
    let Some(deadline) =
        tokio::time::Instant::now().checked_add(std::time::Duration::from_millis(timeout))
    else {
        return Err(McpDelivery::NotSent);
    };
    tokio::pin!(future);
    tokio::time::timeout_at(deadline,async{
        tokio::select!{
            biased;
            _=signal.cancelled()=>{let until=tokio::time::Instant::now().checked_add(std::time::Duration::from_millis(grace)).unwrap_or(deadline).min(deadline);tokio::time::timeout_at(until,future.as_mut()).await.map_err(|_|McpDelivery::PossiblySent)},
            result=future.as_mut()=>Ok(result),
        }
    }).await.unwrap_or(Err(McpDelivery::PossiblySent))
}

fn deduplication(
    runtime: &Runtime,
    binding: &McpBinding,
    invocation: InvocationId,
    params: &Value,
) -> Result<(Value, Option<String>), RuntimeError> {
    let adapter = runtime
        .mcp
        .as_ref()
        .ok_or_else(|| RuntimeError::failure(FailureCode::McpIdentity))?;
    Ok(
        match adapter.deduplication(binding, invocation, params, &runtime.config.limits)? {
            None => (Value::Null, None),
            Some(McpDeduplication::Protocol) => {
                let key = invocation
                    .effect_key(&runtime.config.limits)
                    .map_err(RuntimeError::invariant)?
                    .to_string();
                (
                    object([
                        ("mechanism", Value::Text("protocol".into())),
                        ("key", Value::Text(key.clone())),
                    ])?,
                    Some(key),
                )
            },
            Some(McpDeduplication::Argument { name, value }) => argument(params, name, value)?,
        },
    )
}

fn argument(
    params: &Value,
    name: String,
    value: Value,
) -> Result<(Value, Option<String>), RuntimeError> {
    if map(field(params, "arguments")?)?.get(&name) != Some(&value) {
        return Err(RuntimeError::failure(FailureCode::Policy));
    }
    Ok((
        object([
            ("mechanism", Value::Text("argument".into())),
            ("name", Value::Text(name)),
            ("value", value),
        ])?,
        None,
    ))
}

pub(super) async fn request(
    runtime: &Runtime,
    scope: &ScopeState,
    binding: &McpBinding,
    record: &StoredRecord,
) -> Result<(String, Value, Option<String>), RuntimeError> {
    let args = if let Some(input) = map(field(&record.payload, "inputs")?)?.get("arguments") {
        runtime
            .read_artifact(&scope.context, entry(input)?.ok_or_else(err)?)
            .await?
            .value
    } else {
        object([])?
    };
    encode_request(binding, args, &runtime.config.limits)
}

pub(super) fn encode_request(
    binding: &McpBinding,
    args: Value,
    limits: &htlk_executable::cbor::Limits,
) -> Result<(String, Value, Option<String>), RuntimeError> {
    Ok(match binding.kind() {
        McpBindingKind::Tool { name, .. } => (
            "tools/call".into(),
            object([("name", Value::Text(name.clone())), ("arguments", args)])?,
            None,
        ),
        McpBindingKind::Prompt { name } => (
            "prompts/get".into(),
            object([("name", Value::Text(name.clone())), ("arguments", args)])?,
            None,
        ),
        McpBindingKind::Resource { uri } => (
            "resources/read".into(),
            object([("uri", Value::Text(uri.clone()))])?,
            Some(uri.clone()),
        ),
        McpBindingKind::Template { uri_template } => {
            let uri = crate::expand_uri_template(uri_template, &args, limits)
                .map_err(RuntimeError::invariant)?;
            (
                "resources/read".into(),
                object([("uri", Value::Text(uri.clone()))])?,
                Some(uri),
            )
        },
    })
}

pub(super) fn require_result_policy(
    binding: &McpBinding,
    policy: &McpPolicy,
) -> Result<(), RuntimeError> {
    if binding
        .result_policy()
        .is_some_and(|expected| expected != &policy.result_policy)
    {
        return Err(RuntimeError::failure(FailureCode::Policy));
    }
    Ok(())
}

fn result_policy_value(
    binding: &McpBinding,
    limits: &htlk_executable::cbor::Limits,
) -> Result<Value, RuntimeError> {
    binding
        .result_policy()
        .map(|policy| {
            policy
                .to_value(limits)
                .map_err(|error| RuntimeError::from(crate::ToolNormalizationError::Model(error)))
        })
        .transpose()
        .map(|value| value.unwrap_or(Value::Null))
}
