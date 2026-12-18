//! Bound polling cumulatively and retain interrupted replies during cancellation.
use super::*;

impl McpRemoteTask {
    /// Polls without status notifications. Stops at a final underlying reply, a
    /// status failure, or a finite request/byte/time bound. Local cancellation
    /// explicitly sends tasks/cancel using a fresh token, so an already-cancelled
    /// caller signal cannot suppress remote cancellation. No create RPC is retried.
    pub async fn wait(
        &mut self,
        limits: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskWait, McpTaskError> {
        let end = deadline(&self.session, limits);
        let mut bytes = 0usize;
        let requests = limits
            .requests
            .min(self.session.client_limits().requests_per_session);
        for _ in 0..requests {
            if cancellation.is_cancelled() {
                return self.cancel_after_wait(limits, None).await;
            }
            let step = step_limits(limits, end, bytes)?;
            if self.needs_result_stream() {
                return self.wait_result(limits, step, cancellation).await;
            }
            let observed = match self.poll(step, cancellation.clone()).await {
                Err(McpTaskError::Cancelled) => {
                    return self.cancel_after_wait(limits, None).await;
                },
                result => result?,
            };
            if cancellation.is_cancelled() {
                return self.cancel_after_wait(limits, Some(observed.reply)).await;
            }
            if let Some(observed) = stop_observation(observed, &mut bytes, limits.total_bytes) {
                return Ok(McpTaskWait::Observation(observed));
            }
            // Release the wire response reservation before the next poll. The
            // durable journal integration must save each observation before here.
        }
        Err(McpTaskError::Limit)
    }

    fn needs_result_stream(&self) -> bool {
        self.state.status.is_terminal() || self.state.status == McpTaskStatus::InputRequired
    }

    async fn wait_result(
        &mut self,
        limits: McpTaskLimits,
        step: McpTaskLimits,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpTaskWait, McpTaskError> {
        let result = self.result(step, cancellation.clone()).await?;
        if cancellation.is_cancelled() {
            return self.cancel_after_wait(limits, Some(result.reply)).await;
        }
        Ok(McpTaskWait::Result(result))
    }

    async fn cancel_after_wait(
        &mut self,
        limits: McpTaskLimits,
        interrupted: Option<McpClientReply>,
    ) -> Result<McpTaskWait, McpTaskError> {
        let reply = self.cancel(limits, Arc::new(McpCancellation::new())).await;
        Ok(McpTaskWait::Cancellation {
            reply,
            interrupted: interrupted.map(Box::new),
        })
    }
}

fn stop_observation(
    mut observed: McpTaskReply<McpTaskState>,
    bytes: &mut usize,
    maximum: usize,
) -> Option<McpTaskReply<McpTaskState>> {
    *bytes = bytes.saturating_add(reply_bytes(&observed.reply));
    if *bytes > maximum {
        observed.value = Err(McpTaskError::Limit);
    }
    (!matches!(observed.value, Ok(Some(_)))).then_some(observed)
}

fn step_limits(
    limits: McpTaskLimits,
    end: tokio::time::Instant,
    bytes: usize,
) -> Result<McpTaskLimits, McpTaskError> {
    let mut step = remaining(limits, end)?;
    step.total_bytes = limits
        .total_bytes
        .checked_sub(bytes)
        .filter(|n| *n > 0)
        .ok_or(McpTaskError::Limit)?;
    Ok(step)
}
