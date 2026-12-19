//! Acquire a parked run only for selected commands, then hand off once.
use super::*;

impl Handler<WakeCommand> for Supervisor {
    type Result = AtomicResponse<Self, Result<Value, RuntimeError>>;

    fn handle(&mut self, msg: WakeCommand, _: &mut Context<Self>) -> Self::Result {
        let selected = self.config.scope == crate::execution::ExecutionScope::All
            || self.attached.contains(&msg.0.run);
        let runtime = self.runtime.clone();
        let lease_ms = self.config.lease_ms;
        AtomicResponse::new(Box::pin(
            wake(runtime, msg.0, selected, lease_ms, self.stop.clone())
                .into_actor(self)
                .map(|result, _, ctx| {
                    ctx.notify(crate::execution::Poll);
                    result
                }),
        ))
    }
}

async fn wake(
    runtime: Arc<Runtime>,
    command: Command,
    selected: bool,
    lease_ms: i64,
    stop: Arc<crate::mcp::McpCancellation>,
) -> Result<Value, RuntimeError> {
    if !selected {
        return Err(RuntimeError::failure(FailureCode::Fenced));
    }
    if let Some(response) = recorded(&runtime, &command).await? {
        return Ok(response);
    }
    let (wake_at, lease) = acquire(&runtime, &command.run, lease_ms).await?;
    let result = match crate::execution::processing::validate_wake(&runtime, &lease, &stop).await {
        Ok(()) => apply(runtime.clone(), lease.clone(), command).await,
        Err(error) => Err(error),
    };
    handoff(&runtime, &lease, wake_at, &result).await;
    result
}

async fn acquire(
    runtime: &Runtime,
    run: &RunId,
    lease_ms: i64,
) -> Result<(i64, RunLease), RuntimeError> {
    let wake_at = runtime
        .store
        .parked_deadline(run)
        .await?
        .ok_or_else(|| RuntimeError::failure(FailureCode::Fenced))?;
    let now = runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?;
    let owner = runtime.store.reserve_run_id().await?.to_string();
    let lease = runtime
        .store
        .acquire_inner(
            run,
            owner,
            now,
            now.saturating_add(lease_ms),
            crate::store::Acquisition::Parked,
        )
        .await?;
    Ok((wake_at, lease))
}

async fn handoff(
    runtime: &Runtime,
    lease: &RunLease,
    wake_at: i64,
    result: &Result<Value, RuntimeError>,
) {
    let run = lease.run_id();
    if !matches!(
        result,
        Err(RuntimeError::Storage(
            crate::store::StoreError::CommitUnknown
        ))
    ) && let Ok(header) = runtime.store.run_header(run).await
        && !header.status.is_terminal()
        && header.fence == lease.fence()
        && let Ok(observed) = runtime.clock.now_ms()
    {
        let next = if result.is_ok() {
            observed
        } else {
            wake_at
        };
        // The host receipt is already authoritative. A failing
        // handoff is recovered by lease expiry; never repeat it
        // as part of this command.
        let _ = runtime
            .store
            .park_run(lease, observed, header.sequence, next, true)
            .await;
    }
}
