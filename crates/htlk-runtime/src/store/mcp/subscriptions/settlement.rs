//! Apply acknowledgements only to their original fenced subscription operation.
use super::*;
impl SqliteStore {
    /// Commits a positive/negative delivery fact under exact owner generation,
    /// current live epoch and unique operation identity. Desired-reference changes
    /// do not erase valid ACKs; a later bounded claim converges the new desire.
    ///
    /// # Errors
    /// Returns stale/closed epoch, conflicting settlement, corruption or storage failure.
    pub async fn settle_mcp_subscription(
        &self,
        owner: &McpOwner,
        operation: &McpSubscriptionOperation,
        outcome: McpSubscriptionOutcome,
        now_ms: i64,
    ) -> Result<McpStoredSubscription, StoreError> {
        host_owner(owner)?;
        timestamp(now_ms)?;
        let operation = operation.clone();
        self.subscription_write(owner, now_ms, move |write| {
            write.settle(&operation, outcome)
        })
        .await
    }
}
impl Write<'_> {
    fn settle(
        &self,
        operation: &McpSubscriptionOperation,
        outcome: McpSubscriptionOutcome,
    ) -> Result<McpStoredSubscription, StoreError> {
        let record = self.current(operation.subscription, operation.session)?;
        if operation.generation != self.owner.generation() {
            return Err(StoreError::Fenced);
        }
        let saved = saved(self.tx, operation)?;
        if saved.outcome != "uncertain" {
            if saved.outcome != outcome.as_str() {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(record);
        }
        if record.operation != Some(operation.id) || record.state != McpSubscriptionState::Uncertain
        {
            return Err(StoreError::Conflict);
        }
        self.apply(operation, outcome)?;
        load(self.tx, self.owner, record.id, self.limits)?.ok_or(StoreError::Corrupt)
    }
    fn apply(
        &self,
        operation: &McpSubscriptionOperation,
        outcome: McpSubscriptionOutcome,
    ) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
        } = *self;
        let id = operation.subscription;
        if let Some(state) = transition(operation.action, outcome) {
            tx.execute("UPDATE mcp_resource_subscriptions SET state=?2,operation_id=NULL,revision=revision+1 WHERE subscription_id=?1",params![id.to_string(),state.as_str()])?;
            tx.execute(
                "UPDATE mcp_subscription_operations SET outcome=?2 WHERE operation_id=?1",
                params![operation.id.to_string(), outcome.as_str()],
            )?;
            journal(
                tx,
                owner,
                id,
                match outcome {
                    McpSubscriptionOutcome::Acknowledged => "subscription_acknowledged",
                    _ => "subscription_not_sent",
                },
                now,
                limits,
            )?;
        } else {
            journal(tx, owner, id, "subscription_uncertain", now, limits)?;
        }
        Ok(())
    }
}
struct Saved {
    prior: String,
    outcome: String,
}
fn saved(tx: &Db, operation: &McpSubscriptionOperation) -> Result<Saved, StoreError> {
    let (subscription,session,generation,action,saved)=tx.query_row("SELECT subscription_id,session_id,generation,action,prior_state,outcome FROM mcp_subscription_operations WHERE operation_id=?1",[operation.id.to_string()],read).optional()?.ok_or(StoreError::Missing)?;
    if subscription != operation.subscription.to_string()
        || session != operation.session.to_string()
        || generation != operation.generation
        || McpSubscriptionAction::parse(&action)? != operation.action
        || saved.prior != prior_state(operation.action).as_str()
    {
        return Err(StoreError::Corrupt);
    }
    Ok(saved)
}
fn read(r: &rusqlite::Row<'_>) -> Result<(String, String, i64, String, Saved), rusqlite::Error> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        Saved {
            prior: r.get(4)?,
            outcome: r.get(5)?,
        },
    ))
}
fn prior_state(action: McpSubscriptionAction) -> McpSubscriptionState {
    match action {
        McpSubscriptionAction::Subscribe => McpSubscriptionState::Inactive,
        McpSubscriptionAction::Unsubscribe => McpSubscriptionState::Active,
    }
}
fn transition(
    action: McpSubscriptionAction,
    outcome: McpSubscriptionOutcome,
) -> Option<McpSubscriptionState> {
    use McpSubscriptionAction::{Subscribe, Unsubscribe};
    use McpSubscriptionOutcome::{Acknowledged, NotSent, Uncertain};
    match (action, outcome) {
        (Subscribe, Acknowledged) => Some(McpSubscriptionState::Active),
        (Unsubscribe, Acknowledged) => Some(McpSubscriptionState::Inactive),
        (_, NotSent) => Some(prior_state(action)),
        (_, Uncertain) => None,
    }
}
