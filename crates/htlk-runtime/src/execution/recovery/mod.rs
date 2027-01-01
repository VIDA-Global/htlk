//! Re-admit exact origins, verify checkpoints/producer links and resume saved states.
mod artifacts;
mod attempts;
mod origins;
mod waits;
use super::{
    checkpoint::InvocationCheckpoint,
    control,
    model::*,
    step::{self, Progress},
};
use crate::VerifiedExecutable;
use crate::{
    Runtime, RuntimeError,
    artifact::{ArtifactMetadata, ArtifactProducer},
    failure::FailureCode,
    identity::{ArtifactId, AttemptId, InvocationId, ScopeInstanceId, WaitId},
    records::{InputManifest, ManifestEntry},
    store::{RecordFamily, RunLease, StoreError, StoredRecord},
};
pub(super) use artifacts::VerifiedInputs;
use artifacts::{collect, manifest};
use htlk_analyzer::ScopeUse;
use htlk_executable::{ExecutionLimits, JsonDocument, Operation, PortTable, cbor::Value};
use htlk_executable::{Identifier, Node, cbor::Limits, digest::Digest};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(super) async fn drive(
    runtime: Arc<Runtime>,
    lease: RunLease,
    recovering: bool,
    pure_batch_steps: usize,
) -> Result<Progress, RuntimeError> {
    let result = work(&runtime, &lease, recovering, pure_batch_steps).await;
    finish(runtime, lease, result).await
}

pub(super) async fn work(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    recovering: bool,
    pure_batch_steps: usize,
) -> Result<Progress, RuntimeError> {
    if recovering {
        validate(runtime, lease).await.map(|()| Progress::Changed)
    } else {
        step::tick(runtime.clone(), lease.clone(), pure_batch_steps).await
    }
}

pub(super) async fn finish(
    runtime: Arc<Runtime>,
    lease: RunLease,
    result: Result<Progress, RuntimeError>,
) -> Result<Progress, RuntimeError> {
    match result {
        Err(RuntimeError::Storage(StoreError::Deadline(FailureCode::Timeout))) => {
            // A deadline can cross between a worker's last check and SQLite
            // acceptance. Stop the due scope/node, preserving legal fallbacks.
            control::enforce(runtime, lease).await?;
            Ok(Progress::Changed)
        },
        Err(
            error @ RuntimeError::Storage(
                StoreError::Fenced
                | StoreError::Conflict
                | StoreError::Terminal
                | StoreError::Database
                | StoreError::Closed
                | StoreError::CommitUnknown,
            ),
        ) => Err(error),
        Err(error) => {
            control::stop(
                &runtime,
                &lease,
                control::Target::Run,
                error.code(),
                false,
                vec![],
            )
            .await?;
            Ok(Progress::Terminal)
        },
        result => result,
    }
}

fn corrupt() -> RuntimeError {
    RuntimeError::failure(FailureCode::Digest)
}

type Executable = VerifiedExecutable<'static>;
type Definitions = BTreeMap<ScopeInstanceId, (Arc<Executable>, Digest)>;
type Invocations = BTreeMap<InvocationId, StoredRecord>;

struct Recovery<'a> {
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    fence: i64,
    scopes: Vec<StoredRecord>,
    definitions: Definitions,
    invocations: Invocations,
}

pub(super) async fn validate(runtime: &Arc<Runtime>, lease: &RunLease) -> Result<(), RuntimeError> {
    let Some((artifacts, now)) = evidence(runtime, lease).await? else {
        return Ok(());
    };
    let verified = runtime
        .store
        .recover_artifacts(
            lease,
            artifacts,
            now,
            super::processing::deadline(),
            artifacts::begin(),
        )
        .await?;
    artifacts::confirmed(verified);
    Ok(())
}

// Control authority permits checking history, never repairing it or driving a step.
pub(super) async fn validate_cancel(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    stop: &crate::mcp::McpCancellation,
) -> Result<(), RuntimeError> {
    if stop.is_cancelled() {
        return Err(StoreError::Fenced.into());
    }
    if let Some((artifacts, now)) = evidence(runtime, lease).await? {
        runtime
            .store
            .verify_artifacts(lease, artifacts, now)
            .await?;
    }
    if stop.is_cancelled() {
        return Err(StoreError::Fenced.into());
    }
    Ok(())
}

async fn evidence(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
) -> Result<Option<(Vec<ArtifactId>, i64)>, RuntimeError> {
    let header = runtime.store.run_header(lease.run_id()).await?;
    if header.status.is_terminal() {
        return Ok(None);
    }
    runtime.admitted(header.fingerprint).await?;
    let recovery = Recovery::load(runtime, lease, header.fence, header.root_scope).await?;
    let artifacts = recovery.validate_history().await?;
    let now = runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?;
    super::processing::check()?;
    Ok(Some((artifacts, now)))
}

impl Recovery<'_> {
    async fn validate_history(mut self) -> Result<Vec<ArtifactId>, RuntimeError> {
        super::processing::check()?;
        let artifacts = self.validate_origins().await?;
        self.producers().await?;
        self.attempts().await?;
        self.waits().await?;
        let Self { runtime, lease, .. } = self;
        usage(runtime, lease).await?;
        runtime
            .store
            .validate_run_mcp_interactions(lease.run_id())
            .await?;
        Ok(artifacts.into_iter().collect())
    }
}

impl<'a> Recovery<'a> {
    async fn load(
        runtime: &'a Arc<Runtime>,
        lease: &'a RunLease,
        fence: i64,
        root_id: ScopeInstanceId,
    ) -> Result<Self, RuntimeError> {
        let scopes = control::all(runtime, lease, RecordFamily::Scope).await?;
        let root = scopes
            .iter()
            .find(|s| s.key.id == root_id.to_string())
            .ok_or_else(corrupt)?;
        if root.final_record || string(&root.payload, "status")? != "active" {
            return Err(corrupt());
        }
        Ok(Self {
            runtime,
            lease,
            fence,
            scopes,
            definitions: Definitions::new(),
            invocations: Invocations::new(),
        })
    }

    fn invocation(
        &self,
        record: &StoredRecord,
    ) -> Result<(InvocationId, &StoredRecord), RuntimeError> {
        let id = string(&record.payload, "invocation_id")?
            .parse()
            .map_err(RuntimeError::corrupt)?;
        Ok((id, self.invocations.get(&id).ok_or_else(corrupt)?))
    }

    async fn validate_origins(&mut self) -> Result<BTreeSet<ArtifactId>, RuntimeError> {
        let mut artifacts = BTreeSet::new();
        for scope in &self.scopes {
            let (id, origin) = origins::scope(self.runtime, scope, &mut artifacts).await?;
            self.definitions.insert(id, origin);
        }
        let mut digests = artifacts::take_nodes(&self.runtime.config.limits);
        for node in control::all(self.runtime, self.lease, RecordFamily::Invocation).await? {
            let id = origins::invocation(
                self.runtime,
                &self.definitions,
                &mut digests,
                &node,
                &mut artifacts,
            )
            .await?;
            self.invocations.insert(id, node);
        }
        artifacts::remember_nodes(&self.runtime.config.limits, digests);
        Ok(artifacts)
    }
}

async fn usage(runtime: &Arc<Runtime>, lease: &RunLease) -> Result<(), RuntimeError> {
    let mut outstanding = reservations(runtime, lease).await?;
    for usage in control::all(runtime, lease, RecordFamily::Usage).await? {
        check_usage(&usage, &mut outstanding, &runtime.config.limits)?;
    }
    if !outstanding.is_empty() {
        return Err(corrupt());
    }
    Ok(())
}

fn check_usage(
    usage: &StoredRecord,
    outstanding: &mut BTreeMap<String, i64>,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    ExecutionLimits::from_value(field(&usage.payload, "limits")?, limits)
        .map_err(RuntimeError::corrupt)?;
    let reserved = number(&usage.payload, "concurrency_reserved")?;
    if reserved != outstanding.remove(&usage.key.id).unwrap_or(0)
        || number(&usage.payload, "calls_spent")? < reserved
    {
        return Err(corrupt());
    }
    Ok(())
}

async fn reservations(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
) -> Result<BTreeMap<String, i64>, RuntimeError> {
    let mut outstanding = BTreeMap::<String, i64>::new();
    for reservation in control::all(runtime, lease, RecordFamily::Reservation).await? {
        if reservation.final_record {
            continue;
        }
        let Value::Array(keys) = field(&reservation.payload, "usage_keys")? else {
            return Err(corrupt());
        };
        let mut seen = BTreeSet::new();
        for id in keys {
            let id = text(id)?.to_string();
            if !seen.insert(id.clone()) {
                return Err(corrupt());
            }
            *outstanding.entry(id).or_default() += 1;
        }
    }
    Ok(outstanding)
}
