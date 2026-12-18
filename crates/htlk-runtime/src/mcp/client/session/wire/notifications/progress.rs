//! Progress leases follow the original correlation and never extend its deadline.
use super::*;

impl Wire {
    pub(in crate::mcp::client::session::wire) fn install_task_progress(
        &self,
        id: &McpRequestId,
        lease: Option<ProgressLease>,
        state: &McpTaskState,
    ) {
        if let Err(error) = self.retain_task_progress(lease, state)
            && let Ok(params) = obj([
                ("request_id", id.to_value()),
                ("code", Value::Text(error.code().as_str().into())),
            ])
        {
            // Optional progress retention cannot downgrade a persisted task
            // acceptance or replace its correlated result/error evidence.
            let _ = self.local_event("htlk/progress_unavailable", params);
        }
    }

    pub(in crate::mcp::client::session::wire) fn take_task_progress(
        &self,
        id: &McpRequestId,
        request: &mut PendingRequest,
    ) -> Option<ProgressLease> {
        request
            .progress
            .take()
            .map(|(token, cursor)| ProgressLease {
                request_id: id.clone(),
                token,
                cursor,
                origin: request.context.as_ref().map(|c| c.origin.clone()),
                deadline: request.deadline,
                cancellation: request.cancellation.clone(),
            })
    }

    pub(in crate::mcp::client::session::wire) fn retain_task_progress(
        &self,
        lease: Option<ProgressLease>,
        state: &McpTaskState,
    ) -> Result<(), RuntimeFailure> {
        let Some(mut lease) = lease else {
            return Ok(());
        };
        if state.status().is_terminal() {
            return Ok(());
        }
        let bytes = state
            .task_id()
            .len()
            .saturating_add(
                JsonDocument::from_value(&lease.token.to_value(), &self.limits)
                    .map_err(FailureCode::McpProtocol.redact())?
                    .as_bytes()
                    .len()
                    .saturating_mul(2),
            )
            .saturating_add(
                lease
                    .origin
                    .as_ref()
                    .map_or(0, |origin| origin.run_id.as_str().len()),
            )
            .saturating_add(512);
        let memory = self.reserve(bytes)?;
        let mut progress = self
            .task_progress
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        progress.retain(|_, state| {
            !state.lease.cancellation.is_cancelled()
                && tokio::time::Instant::now() < state.lease.deadline
        });
        if progress.len() >= self.config.limits.requests_per_session {
            return Err(fail(FailureCode::Budget));
        }
        self.clamp_deadline(&mut lease, state)?;
        progress.insert(
            lease.token.clone(),
            TaskProgress {
                lease,
                task_id: state.task_id().into(),
                _memory: memory,
            },
        );
        Ok(())
    }

    fn clamp_deadline(
        &self,
        lease: &mut ProgressLease,
        state: &McpTaskState,
    ) -> Result<(), RuntimeFailure> {
        let now = match &self.config.persistence {
            Some(p) => p.clock.now_ms()?,
            None => crate::clock::CoordinatorClock::now_ms(&crate::clock::SystemClock)?,
        };
        if let Some(ttl) = state.remaining_ttl_ms(now) {
            let current = tokio::time::Instant::now();
            let remaining = lease.deadline.saturating_duration_since(current);
            let ttl = Duration::from_millis(ttl);
            // Clamp before adding an untrusted remote duration; neither huge TTL
            // values nor an already elapsed deadline can extend the request.
            if ttl < remaining {
                lease.deadline = current + ttl;
            }
        }
        Ok(())
    }

    pub(in crate::mcp::client::session::wire) fn rollback_task_progress(&self, id: &McpRequestId) {
        // Failed registration gives no authority over a prior use of the peer's task ID.
        if let Ok(mut progress) = self.task_progress.lock() {
            progress.retain(|_, p| &p.lease.request_id != id);
        }
    }

    pub(in crate::mcp::client::session::wire) fn finish_task_progress(&self, task: &str) {
        if let Ok(mut progress) = self.task_progress.lock() {
            progress.retain(|_, p| p.task_id != task);
        }
    }

    pub(super) fn progress(
        &self,
        document: &JsonDocument,
        associated: Option<&McpRequestId>,
    ) -> Result<McpNotification, RuntimeFailure> {
        let mut update = McpProgress::parse(document, &self.limits)?;
        let mut pending = self
            .pending
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        let found = pending.iter_mut().find(|(_, p)| {
            p.progress
                .as_ref()
                .is_some_and(|(token, _)| token == update.token())
        });
        let Some((id, request)) = found else {
            return self.task_update(&pending, update, associated);
        };
        if associated.is_some_and(|expected| expected != id) {
            return Ok(McpNotification::Ignored(Ignored::WrongProgressRequest));
        }
        Ok(
            if request.cancellation.is_cancelled()
                || tokio::time::Instant::now() >= request.deadline
            {
                McpNotification::Ignored(Ignored::ExpiredProgress)
            } else if !request.sent.load(Ordering::Acquire) {
                McpNotification::Ignored(Ignored::UnknownProgressToken)
            } else if !request
                .progress
                .as_mut()
                .expect("matched")
                .1
                .admit(&mut update)
            {
                McpNotification::Ignored(Ignored::NonMonotonicProgress)
            } else {
                McpNotification::Progress {
                    request_id: id.clone(),
                    origin: request.context.as_ref().map(|c| c.origin.clone()),
                    update,
                }
            },
        )
    }

    fn task_update(
        &self,
        pending: &Pending,
        mut update: McpProgress,
        associated: Option<&McpRequestId>,
    ) -> Result<McpNotification, RuntimeFailure> {
        let mut tasks = self
            .task_progress
            .lock()
            .map_err(FailureCode::Invariant.redact())?;
        let Some(task) = tasks.get_mut(update.token()) else {
            return Ok(McpNotification::Ignored(Ignored::UnknownProgressToken));
        };
        let valid_stream = associated.is_none_or(|id| task.matches(pending, id));
        let lease = &mut task.lease;
        Ok(if !valid_stream {
            McpNotification::Ignored(Ignored::WrongProgressRequest)
        } else if lease.cancellation.is_cancelled() || tokio::time::Instant::now() >= lease.deadline
        {
            McpNotification::Ignored(Ignored::ExpiredProgress)
        } else if !lease.cursor.admit(&mut update) {
            McpNotification::Ignored(Ignored::NonMonotonicProgress)
        } else {
            McpNotification::Progress {
                request_id: lease.request_id.clone(),
                origin: lease.origin.clone(),
                update,
            }
        })
    }
}

impl TaskProgress {
    fn matches(&self, pending: &Pending, id: &McpRequestId) -> bool {
        id == &self.lease.request_id
            || pending.get(id).is_some_and(|p| {
                p.task_target
                    .as_ref()
                    .is_some_and(|(id, _)| id == &self.task_id)
            })
    }
}
