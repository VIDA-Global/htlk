//! A grant belongs to one worker future, never to the run's dormant lifetime.
#[cfg(all(test, feature = "sqlite"))]
mod tests;
use super::{recovery, step::Progress};
use crate::{
    Runtime, RuntimeError,
    failure::FailureCode,
    mcp::{McpCancellation, McpFuture},
    store::RunLease,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// One durable host reservation for one active slice of a fenced run.
#[derive(Clone, Copy, Debug)]
pub struct ProcessingGrant {
    /// Host accounting identity, interpreted with the original lease.
    pub id: i64,
    /// At least one millisecond, representable as a monotonic deadline.
    pub allowance: Duration,
}

/// Trusted host accounting. The host must atomically check ownership, reserve
/// capacity and reconcile outstanding reservations across crashes and handoff.
/// Calls run on calculation workers; bound their latency independently.
pub trait ProcessingBudget: Send + Sync {
    /// Reserve for this exact run, owner and fence. Only `Ok(None)` establishes
    /// exhaustion. An error stops local processing without publishing exhaustion.
    fn reserve<'a>(&'a self, lease: &'a RunLease) -> McpFuture<'a, Option<ProcessingGrant>>;

    /// Idempotently settle the original reservation against its original fence.
    /// Elapsed excludes accounting calls and can exceed the allowance. Malformed
    /// grants settle with zero work. Errors leave accounting uncertain; HTLK
    /// never refunds or retries settlement. Recover missing calls at the host.
    fn settle<'a>(
        &'a self,
        lease: &'a RunLease,
        grant: ProcessingGrant,
        elapsed: Duration,
    ) -> McpFuture<'a, ()>;
}

impl Runtime {
    /// Install trusted active-work accounting before engine launch. Requires
    /// `pure_batch_steps == 1`. Each recovery or graph step reserves separately;
    /// external waits hold no grant. Limits dispatch and progress cooperatively,
    /// not by preempting synchronous work. No storage access occurs here.
    #[must_use]
    pub fn with_processing_budget(mut self, budget: Arc<dyn ProcessingBudget>) -> Self {
        self.processing = Some(budget);
        self
    }
}

tokio::task_local! {
    pub(super) static DEADLINE: Instant;
}

fn exhausted() -> RuntimeError {
    RuntimeError::failure(FailureCode::Budget)
}

pub(super) fn deadline() -> Option<Instant> {
    DEADLINE.try_with(|end| *end).ok()
}

pub(super) fn timeout(limit_ms: u64) -> Result<u64, RuntimeError> {
    DEADLINE
        .try_with(|end| {
            let left = end.saturating_duration_since(Instant::now()).as_millis();
            if left == 0 {
                return Err(exhausted());
            }
            Ok(limit_ms.min(u64::try_from(left).unwrap_or(u64::MAX)))
        })
        .unwrap_or(Ok(limit_ms))
}

pub(super) fn check() -> Result<(), RuntimeError> {
    if deadline().is_some_and(|end| Instant::now() >= end) {
        return Err(exhausted());
    }
    Ok(())
}

pub(super) async fn drive(
    runtime: Arc<Runtime>,
    lease: RunLease,
    recovering: bool,
    batch: usize,
    stop: Arc<McpCancellation>,
) -> Result<Progress, RuntimeError> {
    let Some(budget) = &runtime.processing else {
        return recovery::drive(runtime, lease, recovering, batch).await;
    };
    let Some(grant) = budget.reserve(&lease).await? else {
        return recovery::finish(runtime, lease, Err(exhausted())).await;
    };
    let start = Instant::now();
    let Some(end) = start
        .checked_add(grant.allowance)
        .filter(|_| grant.allowance.as_millis() > 0)
    else {
        budget.settle(&lease, grant, Duration::ZERO).await?;
        return Err(RuntimeError::failure(FailureCode::Profile));
    };
    if stop.is_cancelled() {
        budget.settle(&lease, grant, Duration::ZERO).await?;
        return Ok(Progress::Blocked);
    }
    let result = DEADLINE
        .scope(end, active(&runtime, &lease, recovering))
        .await;
    let settlement = budget.settle(&lease, grant, start.elapsed()).await;
    if settlement.is_err()
        && matches!(
            result,
            Err(RuntimeError::Storage(
                crate::store::StoreError::Fenced | crate::store::StoreError::CommitUnknown
            ))
        )
    {
        return result;
    }
    settlement?;
    recovery::finish(runtime, lease, result).await
}

async fn active(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    recovering: bool,
) -> Result<Progress, RuntimeError> {
    check()?;
    let progress = recovery::work(runtime, lease, recovering, 1).await?;
    if !matches!(progress, Progress::Terminal) {
        check()?;
    }
    Ok(progress)
}
