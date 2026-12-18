//! Checked additive scope mounting, with atomic optional planning-wait closure.
mod inputs;
mod mount;
mod selection;
mod shape;
mod transaction;
use super::{
    host::{self, Command, Operation as HostOperation},
    model::*,
};
use crate::VerifiedExecutable;
use crate::{
    Authorization, HostContext, Runtime, RuntimeError,
    artifact::{ArtifactInput, ArtifactProducer, PreparedArtifact},
    failure::FailureCode,
    identity::{InvocationId, RunId, ScopeInstanceId, WaitId, host_request_digest},
    records::{InputManifest, InputValue, ManifestEntry, SecurityLabels},
    store::{
        RecordFamily, RecordWrite, RootReplacement, RunHeader, RunLease, StoreError, StoredRecord,
        Transition, TransitionContext,
    },
};
use htlk_analyzer::ScopeUse;
use htlk_executable::{
    CanonicalDocument, EdgeDestination, EdgeSource, ExecutionLimits, Expression, ExpressionKind,
    Identifier, Node, Operation, Scope, cbor::Value, digest::Digest,
    record_accounting::RecordAccounting,
};
use shape::shape;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// An input-wait acknowledgement installed atomically with an extension.
#[derive(Clone, Debug)]
pub struct CloseWait {
    /// Exact input wait in the preserved operand.
    pub wait_id: WaitId,
    /// Typed reply proposal, subject to ordinary wait validation.
    pub value: Value,
    /// Principal/method/wait-scoped reply identity.
    pub idempotency_key: String,
}
/// Complete additive installation proposal. Graphs must already be registered.
#[derive(Clone, Debug)]
pub struct ExtensionRequest {
    /// Compare-and-swap active graph identity.
    pub expected_fingerprint: Digest,
    /// Exact registered binary composition.
    pub composed_fingerprint: Digest,
    /// Public inputs; preserved inputs may also inherit their existing values.
    pub inputs: BTreeMap<Identifier, InputValue>,
    /// Optional atomic planning-window acknowledgement.
    pub close_wait: Option<CloseWait>,
}
/// Immutable successful installation receipt, including historical retries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionReceipt {
    /// Installed active graph at the time of the receipt.
    pub active_fingerprint: Digest,
    /// One-based installation number.
    pub extension_number: u64,
}
impl Runtime {
    /// Installs an ordinary binary join around existing work without replaying or
    /// renaming it. Invalid installation or reply changes neither graph nor wait.
    ///
    /// # Errors
    /// Returns stale/terminal/nonadditive proposals, changed preserved inputs,
    /// policy/budget/type/reply failures, or unavailable fenced ownership.
    pub async fn extend_run(
        &self,
        context: &HostContext,
        run: &RunId,
        request: &ExtensionRequest,
        idempotency_key: &str,
    ) -> Result<ExtensionReceipt, RuntimeError> {
        self.policy.authorize(
            context,
            Authorization::ExtendRun {
                run_id: run,
                expected_fingerprint: request.expected_fingerprint,
                composed_fingerprint: request.composed_fingerprint,
            },
        )?;
        self.account_extension(request, idempotency_key)?;
        let command = self.extension_command(context, run, request, idempotency_key)?;
        if host::recorded(self, &command).await?.is_none() {
            request.check_header(&self.store.run_header(run).await?)?;
        }
        let response = host::route(self, command).await?;
        ExtensionReceipt::decode(&response)
    }
    fn account_extension(
        &self,
        request: &ExtensionRequest,
        idempotency_key: &str,
    ) -> Result<(), RuntimeError> {
        if idempotency_key.is_empty() {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let mut accounting = RecordAccounting::new(&self.config.limits)?;
        accounting.text(idempotency_key, 0).map_err(input_limit)?;
        accounting
            .collection(request.inputs.len(), 0)
            .map_err(input_limit)?;
        account_inputs(&mut accounting, &request.inputs)?;
        if let Some(close) = &request.close_wait {
            accounting.value(&close.value, 1).map_err(input_limit)?;
            accounting
                .text(&close.idempotency_key, 1)
                .map_err(input_limit)?;
        }
        Ok(())
    }
    fn extension_command(
        &self,
        context: &HostContext,
        run: &RunId,
        request: &ExtensionRequest,
        idempotency_key: &str,
    ) -> Result<Command, RuntimeError> {
        let inputs = Value::Map(htlk_executable::cbor::Map::try_from_entries(
            request
                .inputs
                .iter()
                .map(|(k, v)| Ok((k.to_string(), v.to_value(&self.config.limits)?)))
                .collect::<Result<Vec<_>, crate::records::RuntimeRecordError>>()?,
        )?);
        let close = request
            .close_wait
            .as_ref()
            .map(|w| {
                object([
                    ("wait_id", Value::Text(w.wait_id.to_string())),
                    ("value", w.value.clone()),
                    ("idempotency_key", Value::Text(w.idempotency_key.clone())),
                ])
            })
            .transpose()?
            .unwrap_or(Value::Null);
        let arguments = Value::Array(vec![
            Value::Text(request.expected_fingerprint.to_string()),
            Value::Text(request.composed_fingerprint.to_string()),
            inputs,
            close,
        ]);
        let digest = host_request_digest(
            context.principal(),
            "extend_run",
            run.as_str(),
            &arguments,
            &self.config.limits,
        )
        .map_err(RuntimeError::invalid_input)?;
        let command = Command {
            run: run.clone(),
            context: context.clone(),
            method: "extend_run".into(),
            target: run.to_string(),
            key: idempotency_key.into(),
            digest,
            operation: HostOperation::Extend {
                request: request.clone(),
            },
        };
        Ok(command)
    }
}
fn account_inputs(
    accounting: &mut RecordAccounting<'_>,
    inputs: &BTreeMap<Identifier, InputValue>,
) -> Result<(), RuntimeError> {
    for (name, value) in inputs {
        accounting.text(name.as_str(), 1).map_err(input_limit)?;
        match value {
            InputValue::Inline(value) => accounting.value(value, 1).map_err(input_limit)?,
            InputValue::Artifact(id) => accounting.text(&id.to_string(), 1).map_err(input_limit)?,
        }
    }
    Ok(())
}
impl ExtensionRequest {
    fn check_header(&self, header: &RunHeader) -> Result<(), RuntimeError> {
        if header.status.is_terminal() {
            return Err(invalid());
        }
        if header.fingerprint != self.expected_fingerprint {
            return Err(RuntimeError::failure(FailureCode::ExtensionConflict));
        }
        Ok(())
    }
}
impl ExtensionReceipt {
    fn decode(response: &Value) -> Result<Self, RuntimeError> {
        Ok(Self {
            active_fingerprint: digest(response, "active_fingerprint")?,
            extension_number: number(response, "extension_number")? as u64,
        })
    }
}
fn invalid() -> RuntimeError {
    RuntimeError::failure(FailureCode::Extension)
}
fn input_limit(_: htlk_executable::record_accounting::EncodingLimitError) -> RuntimeError {
    RuntimeError::failure(FailureCode::Input)
}

pub(super) async fn install(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    command: &Command,
    request: &ExtensionRequest,
) -> Result<Value, RuntimeError> {
    let mut header = runtime.store.run_header(lease.run_id()).await?;
    for _ in 0..8 {
        match install_at(runtime, lease, command, request, &header).await {
            Err(RuntimeError::Storage(StoreError::Conflict)) => {
                let current = runtime.store.run_header(lease.run_id()).await?;
                if current.sequence == header.sequence {
                    break;
                }
                header = current;
            }
            result => return result,
        }
    }
    Err(RuntimeError::failure(FailureCode::ExtensionConflict))
}

async fn install_at(
    runtime: &Runtime,
    lease: &RunLease,
    command: &Command,
    request: &ExtensionRequest,
    header: &RunHeader,
) -> Result<Value, RuntimeError> {
    request.check_header(header)?;
    runtime.policy.authorize(
        &command.context,
        Authorization::ExtendRun {
            run_id: lease.run_id(),
            expected_fingerprint: request.expected_fingerprint,
            composed_fingerprint: request.composed_fingerprint,
        },
    )?;
    let old = runtime.admitted(header.fingerprint).await?;
    let new = runtime.admitted(request.composed_fingerprint).await?;
    let (root, candidates) = shape(old.document(), new.document())?;
    check_limits(new.document())?;
    let attempt = Attempt {
        runtime,
        lease,
        command,
        request,
        header,
        new: &new,
        root,
    };
    let previous = attempt.previous(old.document()).await?;
    attempt.prepare(previous, candidates).await
}
fn check_limits(new: &CanonicalDocument) -> Result<(), RuntimeError> {
    for scope in new.fields().scopes.values() {
        crate::run::reject_unsupported(&scope.fields().limits)?;
        for node in &scope.fields().nodes {
            crate::run::reject_unsupported(&node.fields().limits)?;
        }
    }
    Ok(())
}
struct Attempt<'a> {
    runtime: &'a Runtime,
    lease: &'a RunLease,
    command: &'a Command,
    request: &'a ExtensionRequest,
    header: &'a RunHeader,
    new: &'a VerifiedExecutable<'static>,
    root: &'a Scope,
}
struct Previous {
    scope: StoredRecord,
    generation: i64,
    id: ScopeInstanceId,
    original: InputManifest,
}
struct Selection<'a> {
    preserved: &'a Node,
    manifest: InputManifest,
    artifacts: Vec<PreparedArtifact>,
}
struct Mount<'a> {
    attempt: &'a Attempt<'a>,
    previous: Previous,
    selection: Selection<'a>,
    mount: InvocationId,
    usage: StoredRecord,
    execution_context: HostContext,
    now: i64,
    deadline: i64,
}
impl Attempt<'_> {
    async fn previous(&self, old: &CanonicalDocument) -> Result<Previous, RuntimeError> {
        let Self {
            runtime,
            lease,
            header,
            ..
        } = *self;
        let old_scope = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Scope, header.root_scope))
            .await?;
        if old_scope.final_record
            || digest(&old_scope.payload, "definition_digest")? != old.fields().root_scope
        {
            return Err(invalid());
        }
        let generation = generation(&old_scope)?;
        let id = ScopeInstanceId::extended_root(
            lease.run_id(),
            generation as u64,
            &runtime.config.limits,
        )
        .map_err(RuntimeError::invariant)?;
        let Value::Bytes(checkpoint) = field(&old_scope.payload, "input_checkpoint")? else {
            return Err(err());
        };
        let original = InputManifest::decode(
            checkpoint,
            &old.fields().scopes[&old.fields().root_scope]
                .fields()
                .inputs,
            &runtime.config.limits,
        )?;
        Ok(Previous {
            scope: old_scope,
            generation,
            id,
            original,
        })
    }
    async fn prepare(
        &self,
        previous: Previous,
        candidates: Vec<&Node>,
    ) -> Result<Value, RuntimeError> {
        let Self { runtime, lease, .. } = *self;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        let selection = self.select(&previous, candidates).await?;
        let id = previous.id;
        let preserved = selection.preserved;
        let mount = InvocationId::new(id, preserved.id(), &runtime.config.limits)
            .map_err(RuntimeError::invariant)?;
        let usage = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Usage, "run"))
            .await?;
        let execution_context = execution_context(runtime, &usage, &previous.scope)?;
        let manifest = &selection.manifest;
        let deadline = number(&usage.payload, "deadline_ms")?;
        if now >= deadline {
            return Err(RuntimeError::failure(FailureCode::Timeout));
        }
        runtime.policy.authorize(
            &execution_context,
            Authorization::ReadBoundary {
                run_id: lease.run_id(),
                scope_instance_id: id,
                labels: manifest.influence_labels(),
            },
        )?;
        Mount {
            attempt: self,
            previous,
            selection,
            mount,
            usage,
            execution_context,
            now,
            deadline,
        }
        .install()
        .await
    }
}
fn generation(old_scope: &StoredRecord) -> Result<i64, RuntimeError> {
    let generation = map(&old_scope.payload)?
        .get("extension_number")
        .map(|v| {
            if let Value::Integer(n) = v {
                Ok(*n)
            } else {
                Err(err())
            }
        })
        .transpose()?
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(err)?;
    Ok(generation)
}
fn execution_context(
    runtime: &Runtime,
    usage: &StoredRecord,
    old_scope: &StoredRecord,
) -> Result<HostContext, RuntimeError> {
    let limits =
        ExecutionLimits::from_value(field(&usage.payload, "limits")?, &runtime.config.limits)
            .map_err(RuntimeError::invariant)?;
    let execution_context = HostContext::new(
        string(&old_scope.payload, "principal")?,
        &runtime.config.limits,
    )?;
    let principal_limits = runtime.policy.execution_limits(&execution_context)?;
    crate::run::reject_unsupported(&principal_limits)?;
    crate::run::reject_unsupported(&runtime.config.execution_limits)?;
    if crate::run::min_limits(&[&limits, &runtime.config.execution_limits, &principal_limits])?
        != limits
    {
        return Err(invalid());
    }
    Ok(execution_context)
}
