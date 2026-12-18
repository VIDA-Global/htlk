//! Durable lease-free typed waits, with replies proposed through ordinary acceptance.
use super::{
    model::*,
    step::{self, OutputProposal, ScopeState},
};
use crate::{
    Runtime, RuntimeError,
    failure::FailureCode,
    identity::{InvocationId, WaitId},
    store::{RecordFamily, RunLease, StoredRecord},
};
use htlk_executable::{
    Node, Operation, TypeContext,
    cbor::{self, Value},
};
use std::sync::Arc;
/// Trusted routing policy frozen when an input wait opens. Source topics never
/// grant authority; current submitter grants are checked against this host result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitPolicy {
    /// Host authority namespace required for replies.
    pub authority: String,
    /// Trusted policy version captured with the immutable request.
    pub version: String,
}
impl Default for WaitPolicy {
    fn default() -> Self {
        Self {
            authority: "host".into(),
            version: "0.1".into(),
        }
    }
}
pub(super) async fn operate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
) -> Result<bool, RuntimeError> {
    let invocation: InvocationId = record.key.id.parse().map_err(RuntimeError::invariant)?;
    let wait_id =
        WaitId::input(invocation, &runtime.config.limits).map_err(RuntimeError::invariant)?;
    let input = InputWait {
        runtime,
        lease,
        scope,
        node,
        record,
        invocation,
        wait_id,
    };
    let wait = match runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Wait, wait_id))
        .await
    {
        Ok(wait) => wait,
        Err(crate::store::StoreError::Missing) => {
            return input.open().await;
        }
        Err(error) => return Err(error.into()),
    };
    match string(&wait.payload, "state")?.as_str() {
        "open" => input.expire(&wait).await,
        "accepted" => input.accept(&wait).await,
        _ => Ok(false),
    }
}

struct InputWait<'a> {
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    scope: &'a ScopeState,
    node: &'a Node,
    record: &'a StoredRecord,
    invocation: InvocationId,
    wait_id: WaitId,
}
impl InputWait<'_> {
    async fn open(&self) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            node,
            record,
            wait_id,
            ..
        } = *self;
        let Operation::Wait { topic, timeout_ms } = &node.fields().operation else {
            return Err(err());
        };
        let expiry = self.expiry(*timeout_ms).await?;
        let request = self.request()?;
        let policy = self.policy(request, topic).await?;
        let payload = self.payload(topic, request, policy, expiry)?;
        step::commit(
            runtime,
            lease,
            format!("wait-open:{wait_id}"),
            vec![
                insert(RecordFamily::Wait, wait_id, payload, false),
                update(
                    record,
                    replace(
                        &record.payload,
                        [
                            ("wait_id", Value::Text(wait_id.to_string())),
                            ("reason", Value::Text("waiting_reply".into())),
                        ],
                    )?,
                    false,
                ),
            ],
            None,
        )
        .await?;
        Ok(true)
    }
    async fn expiry(&self, timeout_ms: u64) -> Result<i64, RuntimeError> {
        let Self {
            runtime, record, ..
        } = *self;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        let expiry = now
            .checked_add(i64::try_from(timeout_ms).map_err(RuntimeError::invariant)?)
            .ok_or_else(err)?
            .min(number(&record.payload, "deadline_ms")?);
        Ok(expiry)
    }
    fn request(&self) -> Result<crate::identity::ArtifactId, RuntimeError> {
        let request = entry(
            map(field(&self.record.payload, "inputs")?)?
                .get("request")
                .ok_or_else(err)?,
        )?
        .ok_or_else(err)?;
        Ok(request)
    }
    async fn policy(
        &self,
        request: crate::identity::ArtifactId,
        topic: &str,
    ) -> Result<WaitPolicy, RuntimeError> {
        let Self {
            runtime,
            scope,
            node,
            ..
        } = *self;
        let value = runtime.read_artifact(&scope.context, request).await?;
        let policy = runtime.policy.wait_policy(
            &scope.context,
            scope.executable.fingerprint(),
            node.digest(&runtime.config.limits)
                .map_err(RuntimeError::invariant)?,
            topic,
            &value.value,
        )?;
        if policy.authority.is_empty() || policy.version.is_empty() {
            return Err(RuntimeError::failure(FailureCode::Policy));
        }
        Ok(policy)
    }
    fn payload(
        &self,
        topic: &str,
        request: crate::identity::ArtifactId,
        policy: WaitPolicy,
        expiry: i64,
    ) -> Result<Value, RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            record,
            invocation,
            ..
        } = *self;
        let payload = object([
            ("record_version", Value::Text("0.1".into())),
            ("run_id", Value::Text(lease.run_id().to_string())),
            ("invocation_id", Value::Text(invocation.to_string())),
            ("scope_instance_id", Value::Text(scope.id.to_string())),
            ("purpose", Value::Text("input".into())),
            ("generation", Value::Integer(0)),
            ("topic", Value::Text(topic.into())),
            ("request_artifact_id", Value::Text(request.to_string())),
            (
                "authorization_policy",
                object([
                    ("authority", Value::Text(policy.authority)),
                    ("version", Value::Text(policy.version)),
                    ("requester", Value::Text(scope.context.principal().into())),
                ])?,
            ),
            (
                "response_type",
                node.fields()
                    .outputs
                    .get("value")
                    .ok_or_else(err)?
                    .value_type()
                    .to_value(TypeContext::Value, &runtime.config.limits)
                    .map_err(RuntimeError::invariant)?,
            ),
            ("expires_at", Value::Integer(expiry)),
            (
                "influence_labels",
                field(&record.payload, "influence_labels")?.clone(),
            ),
            ("state", Value::Text("open".into())),
            ("accepted_reply_digest", Value::Null),
            ("reply_value", Value::Null),
        ])?;
        Ok(payload)
    }
    async fn expire(&self, wait: &StoredRecord) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            record,
            wait_id,
            ..
        } = *self;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        if now >= number(&wait.payload, "expires_at")? {
            let mut writes = vec![update(
                wait,
                replace(&wait.payload, [("state", Value::Text("expired".into()))])?,
                true,
            )];
            let failed = replace(
                &record.payload,
                [
                    ("status", Value::Text("failed".into())),
                    (
                        "failure",
                        crate::failure::RuntimeFailure::new(FailureCode::WaitExpired)
                            .to_value(&runtime.config.limits)
                            .map_err(RuntimeError::invariant)?,
                    ),
                    ("reason", Value::Null),
                ],
            )?;
            writes.push(update(record, failed, true));
            step::commit(
                runtime,
                lease,
                format!("wait-expire:{wait_id}"),
                writes,
                None,
            )
            .await?;
            return Ok(true);
        }
        Ok(false)
    }
    async fn accept(&self, wait: &StoredRecord) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            scope,
            node,
            record,
            ..
        } = *self;
        let Value::Bytes(raw) = field(&wait.payload, "reply_value")? else {
            return Err(err());
        };
        let value = cbor::decode(raw, &runtime.config.limits)?;
        let proposed = object([(
            "value",
            object([("state", Value::Text("value".into())), ("value", value)])?,
        )])?;
        step::accept_node(
            runtime,
            lease,
            scope,
            node,
            record,
            OutputProposal {
                values: &proposed,
                influence: labels(&record.payload, &runtime.config.limits)?.union(
                    &labels(&wait.payload, &runtime.config.limits)?,
                    &runtime.config.limits,
                )?,
                parents: vec![],
            },
        )
        .await?;
        Ok(true)
    }
}
