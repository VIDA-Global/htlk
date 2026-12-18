//! Attribute a callback without resetting an ambiguous ancestor or extending its deadline.
use super::*;

pub(super) struct Scope {
    pub(super) token: Arc<McpCancellation>,
    pub(super) deadline: Instant,
    origin_id: Option<McpRequestId>,
    operation: Option<McpAttemptContext>,
    parent_work: Option<Arc<McpHostWorkReceipt>>,
    attribution: McpAttribution,
}

impl Wire {
    pub(super) fn scope(
        &self,
        associated: Option<McpRequestId>,
        related: Option<&McpRemoteTaskRecord>,
        persistence: &McpClientPersistence,
    ) -> Result<Scope, RuntimeFailure> {
        let mut token = McpCancellation::linked(&self.stop);
        let mut deadline = Instant::now() + Duration::from_millis(self.config.limits.timeout_ms);
        let mut origin_id = associated.clone();
        let mut operation = None;
        let mut parent_work = None;
        let mut attribution = if associated.is_some() {
            McpAttribution::ResponseStream
        } else {
            McpAttribution::Session
        };
        if let Some(related) = related {
            attribution = McpAttribution::RelatedTask;
            origin_id = None;
            let now = persistence.clock.now_ms()?;
            let remaining = related.deadline_ms.saturating_sub(now).max(0) as u64;
            deadline = deadline.min(Instant::now() + Duration::from_millis(remaining));
            operation = related.origin.clone().map(|origin| McpAttemptContext {
                origin,
                server: self
                    .server
                    .digest(&self.limits)
                    .expect("validated identity"),
                deadline_ms: related.deadline_ms,
                labels: related.labels.clone(),
                graph_attempt: None,
            });
        } else {
            let pending = self
                .pending
                .lock()
                .map_err(FailureCode::Invariant.redact())?;
            if origin_id.is_none() && matches!(self.transport, Transport::Stdio { .. }) {
                origin_id = serialized(&pending)?;
                if origin_id.is_some() {
                    attribution = McpAttribution::SerializedOperation;
                }
            }
            if let Some(parent) = origin_id.as_ref().and_then(|id| pending.get(id)) {
                parent_work = parent.parent.clone();
                operation = parent.context.clone();
                token.parents.push(parent.cancellation.state.clone());
                token
                    .parents
                    .extend(parent.cancellation.parents.iter().cloned());
                deadline = deadline.min(parent.deadline);
            }
        }
        Ok(Scope {
            token: Arc::new(token),
            deadline,
            origin_id,
            operation,
            parent_work,
            attribution,
        })
    }

    pub(super) fn context(
        &self,
        scope: Scope,
        id: Digest,
        request_id: McpRequestId,
        related: Option<&McpRemoteTaskRecord>,
        persistence: &McpClientPersistence,
    ) -> Result<McpInteractionContext, RuntimeFailure> {
        let Scope {
            token,
            deadline,
            origin_id,
            operation,
            parent_work,
            attribution,
        } = scope;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        let deadline_ms = persistence
            .clock
            .now_ms()?
            .checked_add(i64::try_from(remaining).map_err(FailureCode::Profile.redact())?)
            .ok_or_else(FailureCode::Profile.on_missing())?;
        self.check_operation(operation.as_ref())?;
        // Host-owned tasks also carry an absolute cutoff. Converting a monotonic
        // duration back to coordinator time must not renew their authority.
        let authority = related
            .map(|task| (&task.labels, task.deadline_ms))
            .or_else(|| operation.as_ref().map(|op| (&op.labels, op.deadline_ms)));
        let context = McpInteractionContext {
            work: None,
            progress: None,
            labels: authority.map_or_else(Default::default, |(labels, _)| labels.clone()),
            owner: self.owner.clone(),
            server: self.server.clone(),
            epoch: self.epoch,
            interaction_id: id,
            request_id,
            originating_request_id: origin_id,
            depth: parent_work.as_ref().map_or(1, |parent| parent.depth + 1),
            origin: operation.as_ref().map(|operation| operation.origin.clone()),
            attribution,
            task_id: related
                .as_ref()
                .and_then(|record| record.task.as_ref())
                .map(|state| state.task_id().to_owned()),
            parent_interaction: parent_work.as_ref().map(|parent| parent.interaction_id),
            deadline_ms: authority.map_or(deadline_ms, |(_, limit)| deadline_ms.min(limit)),
            cancellation: token,
        };
        if context.depth > self.config.limits.callback_depth {
            return Err(fail(FailureCode::Budget));
        }
        Ok(context)
    }

    fn check_operation(&self, operation: Option<&McpAttemptContext>) -> Result<(), RuntimeFailure> {
        if let Some(operation) = operation
            && (operation.server
                != self
                    .server
                    .digest(&self.limits)
                    .map_err(FailureCode::McpIdentity.redact())?
                || !matches!(self.owner.scope(), McpOwnerScope::Run(run) if run == &operation.origin.run_id))
        {
            return Err(fail(FailureCode::McpIdentity));
        }
        Ok(())
    }
}

fn serialized(pending: &Pending) -> Result<Option<McpRequestId>, RuntimeFailure> {
    if pending.len() == 1 {
        return Ok(pending.keys().next().cloned());
    }
    if pending.values().any(|request| request.parent.is_some()) {
        // A waiting ancestor and its native child are both outstanding.
        // Stdio carries no response-stream proof selecting either one.
        // Do not turn this into fresh standalone work with a reset parent.
        return Err(fail(FailureCode::McpIdentity));
    }
    Ok(None)
}
