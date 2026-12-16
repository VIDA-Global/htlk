//! Persist replay decisions with the exact failed attempt.
use super::*;
pub(super) struct FailedAttempt<'a> {
    pub record: &'a StoredRecord,
    pub attempt: &'a StoredRecord,
    pub code: FailureCode,
    pub policy: &'a McpPolicy,
}
impl FailedAttempt<'_> {
    pub(super) async fn resolve(
        &self,
        runtime: &Arc<Runtime>,
        lease: &RunLease,
        node: &Node,
    ) -> Result<bool, RuntimeError> {
        let Self { record, code, .. } = *self;
        let (attempt_number, delay) = self.retry(node)?;
        if let Some(delay) = delay
            && self.schedule(runtime, lease, attempt_number, delay).await?
        {
            return Ok(true);
        }
        step::finish_node(
            runtime,
            lease,
            record,
            NodeCompletion::Failed(crate::failure::RuntimeFailure::new(code)),
            labels(&record.payload, &runtime.config.limits)?,
            vec![self.decision("failed")?],
        )
        .await?;
        Ok(true)
    }
    fn retry(&self, node: &Node) -> Result<(u64, Option<u64>), RuntimeError> {
        let Self {
            attempt,
            code,
            policy,
            ..
        } = *self;
        let Operation::Mcp { retry, .. } = &node.fields().operation else {
            return Err(err());
        };
        let attempt_number =
            u64::try_from(number(&attempt.payload, "number")?).map_err(RuntimeError::invariant)?;
        let delay = if map(&attempt.payload)?.get("host_recovered") == Some(&Value::Bool(true)) {
            None
        } else {
            crate::execution::retry::replay_delay(retry, attempt_number, code, policy.replay_safe)?
        };
        Ok((attempt_number, delay))
    }
    fn decision(&self, disposition: &str) -> Result<crate::store::RecordWrite, RuntimeError> {
        let Self {
            record,
            attempt,
            code,
            policy,
        } = *self;
        Ok(insert(
            RecordFamily::Observation,
            format!("{}:decision", attempt.key.id),
            object([
                ("invocation_id", Value::Text(record.key.id.clone())),
                ("attempt_id", Value::Text(attempt.key.id.clone())),
                ("failure_code", Value::Text(code.to_string())),
                ("decision", Value::Text(disposition.into())),
                ("policy_version", Value::Text(policy.policy_version.clone())),
                ("replay_authorized", Value::Bool(policy.replay_safe)),
                (
                    "influence_labels",
                    field(&record.payload, "influence_labels")?.clone(),
                ),
            ])?,
            true,
        ))
    }
    async fn schedule(
        &self,
        runtime: &Runtime,
        lease: &RunLease,
        attempt_number: u64,
        delay: u64,
    ) -> Result<bool, RuntimeError> {
        let record = self.record;
        let now = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        let due = now.saturating_add(i64::try_from(delay).map_err(RuntimeError::invariant)?);
        if due < number(&record.payload, "deadline_ms")? {
            let payload = replace(
                &record.payload,
                [
                    ("attempt_id", Value::Null),
                    ("retry_at", Value::Integer(due)),
                    ("reason", Value::Text("retry_delay".into())),
                ],
            )?;
            step::commit(
                runtime,
                lease,
                format!("retry:{}:{attempt_number}", record.key.id),
                vec![update(record, payload, false), self.decision("retry")?],
                None,
            )
            .await?;
            return Ok(true);
        }
        Ok(false)
    }
}
