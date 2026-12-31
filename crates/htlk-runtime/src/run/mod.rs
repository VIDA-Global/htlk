//! Host run admission and immutable initial scope checkpoints.
mod initial;
mod inputs;
use crate::VerifiedExecutable;
use crate::influence::{InfluenceContext, InfluenceEnvironment, ReferenceInfluence};
use crate::{
    Authorization, EvaluationFrame, EvaluationValue, HostContext, Runtime, RuntimeError,
    artifact::{ArtifactInput, ArtifactMetadata, ArtifactProducer},
    failure::{FailureBoundary, FailureCode},
    identity::{ArtifactId, host_request_digest},
    records::{InputValue, ManifestEntry, SecurityLabels},
    store::runs::{AdmissionTime, HostRequest},
    validate_typed_value,
};
use crate::{
    artifact::PreparedArtifact,
    failure::RuntimeFailure,
    identity::{RunId, ScopeInstanceId},
    records::InputManifest,
    store::{RecordFamily, RecordKey, RecordWrite, StoreError},
};
use htlk_analyzer::{ExpressionSite, ScopeUse};
use htlk_executable::{
    ExecutionLimits,
    cbor::{Limits, Map, Value},
    digest::Digest,
};
use htlk_executable::{Identifier, ValueReference, record_accounting::RecordAccounting};
use std::{collections::BTreeMap, sync::Arc};

/// Stable logical result of an idempotent start request. Root contract failure is
/// recorded on the created run and does not turn this receipt into a host error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStarted {
    /// Unique durable host run identity.
    pub run_id: RunId,
}

/// Original host arguments shared by absolute admission and receipt reconciliation.
/// Retain these and the exact deadline across retries.
#[derive(Clone, Copy)]
pub struct RunStartRequest<'a> {
    /// Principal whose current authorization is checked before receipt lookup.
    pub context: &'a HostContext,
    /// Exact executable identity.
    pub fingerprint: Digest,
    /// Original typed inputs, including any artifact references.
    pub inputs: &'a BTreeMap<Identifier, InputValue>,
    /// Stable key for this logical admission.
    pub idempotency_key: &'a str,
    /// Requested execution ceilings, before applying host policy.
    pub limits: Option<&'a ExecutionLimits>,
}

impl Runtime {
    /// Validates complete typed host inputs and supported budgets, freezes the root
    /// manifest and atomically creates its input artifacts, root, timers, journal,
    /// outbox and principal/method/target receipt. Valid root contract failures create
    /// failed runs; invalid host values create no run or executable graph work.
    ///
    /// Idempotency retention is advertised by RuntimeConfig. A historical identical
    /// receipt is returned before requiring old native code or old input bytes.
    ///
    /// # Errors
    /// Returns current authorization, conflicting key, invalid ingress, unsupported
    /// enforcement, native admission or atomic storage failure.
    pub async fn start_run(
        &self,
        context: &HostContext,
        fingerprint: Digest,
        inputs: &BTreeMap<Identifier, InputValue>,
        idempotency_key: &str,
        limits: Option<&ExecutionLimits>,
    ) -> Result<RunStarted, RuntimeError> {
        self.start_run_inner(
            RunStartRequest {
                context,
                fingerprint,
                inputs,
                idempotency_key,
                limits,
            },
            None,
        )
        .await
    }

    /// Starts a run subject to a caller-frozen, exclusive epoch-millisecond deadline.
    /// The coordinator checks it after acquiring write authority. Both the run and
    /// root scope retain the earlier of this bound and their existing limits.
    /// A retained identical receipt wins even after the deadline; the bound is part
    /// of the original request identity. Reuse of expired indexed evidence is refused.
    ///
    /// # Errors
    /// Returns the same admission errors as [`Self::start_run`], plus an elapsed
    /// deadline or expired receipt. After an uncertain commit, use
    /// [`Self::reconcile_run_start`] to check for positive evidence without admission.
    pub async fn start_run_not_after(
        &self,
        start: RunStartRequest<'_>,
        not_after_ms: i64,
    ) -> Result<RunStarted, RuntimeError> {
        self.start_run_inner(start, Some(not_after_ms)).await
    }

    /// Computes the canonical run admission identity before a host submits work.
    /// `None` identifies the relative API; `Some` identifies the frozen absolute API.
    ///
    /// # Errors
    /// Returns invalid or out-of-bounds arguments.
    pub fn start_run_request_digest(
        &self,
        context: &HostContext,
        fingerprint: Digest,
        inputs: &BTreeMap<Identifier, InputValue>,
        limits: Option<&ExecutionLimits>,
        not_after_ms: Option<i64>,
    ) -> Result<Digest, RuntimeError> {
        if not_after_ms.is_some_and(|deadline| deadline < 0) {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let requested = limits.cloned().unwrap_or_default();
        let arguments = request_arguments(inputs, &requested, not_after_ms, &self.config.limits)?;
        host_request_digest(
            context.principal(),
            "start_run",
            &fingerprint.to_string(),
            &arguments,
            &self.config.limits,
        )
        .map_err(RuntimeError::invalid_input)
    }

    /// Checks a retained receipt for the exact original request without admitting work.
    /// `None` means no retained receipt was found, not that admission did not commit.
    /// A known run's initialization journal can still provide positive historical evidence.
    ///
    /// # Errors
    /// Returns current authorization, conflicting identity, or lookup failure.
    pub async fn reconcile_run_start(
        &self,
        start: RunStartRequest<'_>,
        not_after_ms: Option<i64>,
    ) -> Result<Option<RunStarted>, RuntimeError> {
        let requested = start.limits.cloned().unwrap_or_default();
        let request = self.start_request(start, &requested, not_after_ms)?;
        Ok(self
            .store
            .host_receipt(&request, self.clock.now_ms()?)
            .await?
            .map(|run_id| RunStarted { run_id }))
    }

    fn start_request(
        &self,
        start: RunStartRequest<'_>,
        limits: &ExecutionLimits,
        not_after_ms: Option<i64>,
    ) -> Result<HostRequest, RuntimeError> {
        let RunStartRequest {
            context,
            fingerprint,
            inputs,
            idempotency_key,
            ..
        } = start;
        self.policy
            .authorize(context, Authorization::StartRun { fingerprint, limits })?;
        if idempotency_key.is_empty() {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let request = HostRequest {
            principal: context.principal().into(),
            method: "start_run".into(),
            target: fingerprint.to_string(),
            key: idempotency_key.into(),
            digest: self.start_run_request_digest(
                context,
                fingerprint,
                inputs,
                Some(limits),
                not_after_ms,
            )?,
        };
        request.check(&self.config.limits)?;
        Ok(request)
    }

    async fn start_run_inner(
        &self,
        start: RunStartRequest<'_>,
        not_after_ms: Option<i64>,
    ) -> Result<RunStarted, RuntimeError> {
        let requested = start.limits.cloned().unwrap_or_default();
        let request = self.start_request(start, &requested, not_after_ms)?;
        let now = self.clock.now_ms()?;
        if let Some(run_id) = self.store.host_receipt(&request, now).await? {
            return Ok(RunStarted { run_id });
        }
        let executable = self.pin_start(start.fingerprint).await?;
        let admission = Admission {
            runtime: self,
            executable: &executable,
            start,
            now,
        };
        let prepared = admission.prepare(requested).await?;
        // Never hold a management transaction across local acceptance.
        // Concurrent requests at the winning owner still race on its receipt.
        if let Some(binding) = &self.store.binding {
            let data = self.data.as_ref().ok_or(StoreError::Closed)?;
            data.assign(&request, &binding.owner).await?;
        }
        self.initialize(prepared, request, now, not_after_ms).await
    }

    async fn initialize(
        &self,
        prepared: PreparedRun,
        request: HostRequest,
        now: i64,
        not_after_ms: Option<i64>,
    ) -> Result<RunStarted, RuntimeError> {
        let time = match not_after_ms {
            Some(not_after_ms) => AdmissionTime::Absolute {
                not_after_ms,
                observed: now,
                clock: self.clock.clone(),
            },
            None => AdmissionTime::Relative(self.clock.now_ms()?.max(now)),
        };
        let run_id = self
            .store
            .initialize_run(
                prepared,
                request,
                time,
                self.config.idempotency_retention_ms as i64,
            )
            .await?;
        crate::execution::hint(self);
        Ok(RunStarted { run_id })
    }
}

struct Admission<'a> {
    runtime: &'a Runtime,
    executable: &'a VerifiedExecutable<'static>,
    start: RunStartRequest<'a>,
    now: i64,
}

impl Admission<'_> {
    fn root(&self) -> &htlk_executable::Scope {
        let fields = self.executable.document().fields();
        &fields.scopes[&fields.root_scope]
    }

    async fn prepare(&self, requested: ExecutionLimits) -> Result<PreparedRun, RuntimeError> {
        let RunStartRequest {
            fingerprint,
            inputs,
            context,
            ..
        } = self.start;
        let root = self.root();
        if inputs
            .keys()
            .any(|name| root.fields().inputs.get(name.as_str()).is_none())
        {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let (run_limits, scope_limits) = self.effective_limits(&requested)?;
        let bound = self.bind().await?;
        let run_id = self.runtime.store.reserve_run_id().await?;
        let (manifest, artifacts, failure) = self.freeze(&run_id, &bound)?;
        Ok(PreparedRun {
            run_id,
            fingerprint,
            definition: self.executable.document().fields().root_scope,
            principal: context.principal().into(),
            inputs: manifest,
            artifacts,
            failure,
            run_limits,
            scope_limits,
            requested_limits: requested,
            audit_retention_ms: self.runtime.config.audit_retention_ms as i64,
            limits: self.runtime.config.limits.clone(),
        })
    }

    fn effective_limits(
        &self,
        requested: &ExecutionLimits,
    ) -> Result<(ExecutionLimits, ExecutionLimits), RuntimeError> {
        let executable = self.executable;
        let root = self.root();
        let principal_limits = self.runtime.policy.execution_limits(self.start.context)?;
        for settings in [
            requested,
            &self.runtime.config.execution_limits,
            &principal_limits,
            &executable.policy().fields().defaults,
        ] {
            reject_unsupported(settings)?;
        }
        check_scope_limits(executable)?;
        let run_limits = min_limits(&[
            &executable.policy().fields().defaults,
            &self.runtime.config.execution_limits,
            &principal_limits,
            requested,
        ])?;
        let scope_limits = min_limits(&[&run_limits, &root.fields().limits])?;
        check_timeout(&run_limits)?;
        Ok((run_limits, scope_limits))
    }
}

fn check_scope_limits(executable: &VerifiedExecutable<'_>) -> Result<(), RuntimeError> {
    for scope in executable.document().fields().scopes.values() {
        reject_unsupported(&scope.fields().limits)?;
        for node in &scope.fields().nodes {
            reject_unsupported(&node.fields().limits)?;
        }
    }
    Ok(())
}

fn check_timeout(run_limits: &ExecutionLimits) -> Result<(), RuntimeError> {
    if std::time::Instant::now()
        .checked_add(std::time::Duration::from_millis(
            run_limits
                .timeout_ms()
                .ok_or_else(|| RuntimeError::failure(FailureCode::Profile))?,
        ))
        .is_none()
    {
        return Err(RuntimeError::failure(FailureCode::Profile));
    }
    Ok(())
}

fn request_arguments(
    inputs: &BTreeMap<Identifier, InputValue>,
    limits: &ExecutionLimits,
    not_after_ms: Option<i64>,
    codec: &Limits,
) -> Result<Value, RuntimeError> {
    let mut accounting = RecordAccounting::new(codec)?;
    accounting
        .collection(inputs.len(), 0)
        .map_err(RuntimeError::invalid_input)?;
    let mut values = Vec::new();
    for (name, input) in inputs {
        accounting
            .text(name.as_str(), 1)
            .map_err(RuntimeError::invalid_input)?;
        let value = input.to_value(codec)?;
        accounting
            .value(&value, 1)
            .map_err(RuntimeError::invalid_input)?;
        values.push((name.to_string(), value));
    }
    let mut arguments = vec![
        ("inputs".into(), Value::Map(Map::try_from_entries(values)?)),
        (
            "limits".into(),
            limits
                .to_value(codec)
                .map_err(RuntimeError::invalid_input)?,
        ),
    ];
    if let Some(deadline) = not_after_ms {
        arguments.push(("not_after_ms".into(), Value::Integer(deadline)));
    }
    Ok(Value::Map(Map::try_from_entries(arguments)?))
}

pub(crate) fn reject_unsupported(limits: &ExecutionLimits) -> Result<(), RuntimeError> {
    if limits.max_tokens().is_some() || limits.max_cost_units().is_some() {
        return Err(RuntimeError::failure(FailureCode::BudgetUnsupported));
    }
    Ok(())
}

pub(crate) fn min_limits(layers: &[&ExecutionLimits]) -> Result<ExecutionLimits, RuntimeError> {
    let mut result = ExecutionLimits::new();
    macro_rules! field {
        ($get:ident,$set:ident) => {
            if let Some(value) = layers.iter().filter_map(|l| l.$get()).min() {
                result = result
                    .$set(value)
                    .map_err(|_| RuntimeError::failure(FailureCode::Profile))?;
            }
        };
    }
    field!(timeout_ms, with_timeout_ms);
    field!(attempt_timeout_ms, with_attempt_timeout_ms);
    field!(max_concurrency, with_max_concurrency);
    field!(max_mcp_calls, with_max_mcp_calls);
    field!(max_tokens, with_max_tokens);
    field!(max_cost_units, with_max_cost_units);
    Ok(result)
}

pub(crate) struct PreparedRun {
    pub(crate) audit_retention_ms: i64,
    pub run_id: RunId,
    pub fingerprint: Digest,
    pub definition: Digest,
    pub principal: String,
    pub inputs: InputManifest,
    pub artifacts: Vec<PreparedArtifact>,
    pub failure: Option<RuntimeFailure>,
    pub run_limits: ExecutionLimits,
    pub scope_limits: ExecutionLimits,
    pub requested_limits: ExecutionLimits,
    pub limits: Limits,
}
