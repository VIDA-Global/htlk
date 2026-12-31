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
/// Graph steps and ordinary recovery call from calculation workers. Parked
/// command recovery can call from a supervisor or coordinator handling the
/// command atomically. Keep futures nonblocking, bound accounting latency
/// independently and avoid waiting on the actor handling the command.
pub trait ProcessingBudget: Send + Sync {
    /// Permit separate child visibility commits within one strictly bounded
    /// local slice. The total decisions, deadline and fence remain unchanged.
    fn split_local_publication(&self) -> bool {
        false
    }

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

    /// Optionally settle a confirmed local publication and reserve one fresh
    /// grant atomically under the same owner. Returning no future leaves both
    /// operations to the ordinary scheduler. A submitted future owns settlement
    /// even on error. Never retry it or refund an indeterminate transaction.
    /// Only a confirmed settlement and known exhaustion may yield Ok(None).
    fn settle_and_reserve<'a>(
        &'a self,
        _lease: &'a RunLease,
        _grant: ProcessingGrant,
        _elapsed: Duration,
    ) -> Option<McpFuture<'a, Option<ProcessingGrant>>> {
        None
    }
}

impl Runtime {
    /// Install trusted active-work accounting before engine launch. Each recovery,
    /// bounded local batch or individual graph step reserves separately;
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
    pub(super) static STOP: Arc<McpCancellation>;
    static CONTINUATION: Option<McpCancellation>;
    static PUBLISHED: std::cell::Cell<bool>;
}

pub(super) fn check_proposal() -> Result<(), RuntimeError> {
    if STOP.try_with(|token| token.is_cancelled()).unwrap_or(false) {
        return Err(crate::store::StoreError::Fenced.into());
    }
    check()
}

pub(super) fn can_continue() -> bool {
    CONTINUATION
        .try_with(|v| v.as_ref().is_some_and(|stop| !stop.is_cancelled()))
        .unwrap_or(false)
        && deadline().is_some_and(|end| {
            end.saturating_duration_since(Instant::now()) > Duration::from_millis(250)
        })
}

pub(super) fn published_local() {
    let _ = PUBLISHED.try_with(|done| done.set(true));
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
        return STOP
            .scope(stop, recovery::drive(runtime, lease, recovering, batch))
            .await;
    };
    let result = STOP
        .scope(
            stop.clone(),
            metered(&runtime, &lease, recovering, batch, budget.as_ref(), &stop),
        )
        .await?;
    recovery::finish(runtime, lease, result).await
}

pub(super) async fn validate_wake(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    stop: &McpCancellation,
) -> Result<(), RuntimeError> {
    let Some(budget) = &runtime.processing else {
        return recovery::validate(runtime, lease).await;
    };
    match metered(runtime, lease, true, 1, budget.as_ref(), stop).await? {
        Ok(Progress::Changed) => Ok(()),
        Ok(_) => Err(crate::store::StoreError::Fenced.into()),
        Err(error) if error.code() == FailureCode::Budget => {
            recovery::finish(runtime.clone(), lease.clone(), Err(error)).await?;
            Err(exhausted())
        },
        Err(error) => Err(error),
    }
}

// Only the inner result is eligible for durable execution failure handling.
// Provider errors must never be interpreted as evidence of exhaustion.
async fn metered(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    recovering: bool,
    batch: usize,
    budget: &dyn ProcessingBudget,
    stop: &McpCancellation,
) -> Result<Result<Progress, RuntimeError>, RuntimeError> {
    if stop.is_cancelled() {
        return Ok(Ok(Progress::Blocked));
    }
    let Some(mut grant) = budget.reserve(lease).await? else {
        return Ok(Err(exhausted()));
    };
    // Yield between short bursts for fairness. Only confirmed, purely local
    // publications can request a successor. Every tick has its own deadline.
    let burst = Instant::now();
    let mut remaining = 3;
    loop {
        let start = Instant::now();
        let Some(end) = start
            .checked_add(grant.allowance)
            .filter(|_| grant.allowance.as_millis() > 0)
        else {
            budget.settle(lease, grant, Duration::ZERO).await?;
            return Err(RuntimeError::failure(FailureCode::Profile));
        };
        if stop.is_cancelled() {
            budget.settle(lease, grant, Duration::ZERO).await?;
            return Ok(Ok(Progress::Blocked));
        }
        let (result, published) =
            metered_tick(runtime, lease, recovering, batch, end, (budget, stop)).await;
        let elapsed = start.elapsed();
        if may_rotate(
            published,
            recovering,
            &result,
            remaining,
            stop,
            burst.elapsed() < runtime.tuning.batch_slice,
        ) && let Some(rotate) = budget.settle_and_reserve(lease, grant, elapsed)
        {
            let Some(next) = rotate.await? else {
                return Ok(Err(exhausted()));
            };
            grant = next;
            remaining -= 1;
            continue;
        }
        return settle_tick(result, budget.settle(lease, grant, elapsed).await);
    }
}

fn may_rotate(
    published: bool,
    recovering: bool,
    result: &Result<Progress, RuntimeError>,
    remaining: usize,
    stop: &McpCancellation,
    within_slice: bool,
) -> bool {
    published
        && !recovering
        && matches!(result, Ok(Progress::Changed))
        && remaining > 0
        && !stop.is_cancelled()
        && within_slice
}

fn settle_tick(
    result: Result<Progress, RuntimeError>,
    settlement: Result<(), crate::failure::RuntimeFailure>,
) -> Result<Result<Progress, RuntimeError>, RuntimeError> {
    if settlement.is_err()
        && matches!(
            result,
            Err(RuntimeError::Storage(
                crate::store::StoreError::Fenced | crate::store::StoreError::CommitUnknown
            ))
        )
    {
        return Ok(result);
    }
    settlement?;
    Ok(result)
}

async fn metered_tick(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    recovering: bool,
    batch: usize,
    end: Instant,
    control: (&dyn ProcessingBudget, &McpCancellation),
) -> (Result<Progress, RuntimeError>, bool) {
    let (budget, stop) = control;
    let continuation = (!recovering && batch > 1 && budget.split_local_publication())
        .then(|| McpCancellation::linked(stop));
    let (result, published) = PUBLISHED
        .scope(std::cell::Cell::new(false), async {
            let result = DEADLINE
                .scope(
                    end,
                    CONTINUATION.scope(
                        continuation,
                        Box::pin(active(runtime, lease, recovering, batch)),
                    ),
                )
                .await;
            (result, PUBLISHED.with(std::cell::Cell::get))
        })
        .await;
    (result, published)
}

async fn active(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    recovering: bool,
    batch: usize,
) -> Result<Progress, RuntimeError> {
    check()?;
    let progress = recovery::work(runtime, lease, recovering, batch).await?;
    if !matches!(progress, Progress::Terminal) {
        check()?;
    }
    Ok(progress)
}
