//! Track consumer desire separately from dispatch claims and explicit restoration.
use super::*;
impl SqliteStore {
    /// Persists subscriber desire and, only when needed, a unique uncertain remote
    /// operation in one immediate transaction. Duplicate consumer keys do not add
    /// references. Closed/foreign epochs require explicit restoration.
    ///
    /// # Errors
    /// Returns invalid/quota input, stale owner/session, corruption or storage failure.
    pub async fn set_mcp_subscription_intent(
        &self,
        owner: &McpOwner,
        intent: McpSubscriptionIntent,
        budget: McpSubscriptionLimits,
        now_ms: i64,
    ) -> Result<McpSubscriptionClaim, StoreError> {
        host_owner(owner)?;
        timestamp(now_ms)?;
        validate_keys(&intent.uri, &intent.subscriber, &self.config.limits)?;
        validate_budget(budget, &self.config.limits)?;
        self.subscription_write(owner, now_ms, move |write| write.set(intent, budget))
            .await
    }
    /// Claims a necessary follow-up after a concurrent desire change. Uncertain
    /// operations are never reclaimed, and this operation never rebinds epochs.
    ///
    /// # Errors
    /// Returns stale authority, missing selection, quota or storage failure.
    pub async fn claim_mcp_subscription(
        &self,
        owner: &McpOwner,
        session: Digest,
        id: Digest,
        budget: McpSubscriptionLimits,
        now_ms: i64,
    ) -> Result<McpSubscriptionClaim, StoreError> {
        host_owner(owner)?;
        timestamp(now_ms)?;
        validate_budget(budget, &self.config.limits)?;
        self.subscription_write(owner, now_ms, move |write| {
            let record = write.current(id, session)?;
            claim(
                write.tx,
                write.owner,
                record,
                budget,
                write.now,
                write.limits,
            )
        })
        .await
    }
    /// Explicitly authorizes restoration from the exact previous epoch. A still-
    /// live epoch cannot be replaced in the same generation. New generations may
    /// restore old desired intent while all old acknowledgement claims stay fenced.
    /// No prior RPC or content acquisition is replayed by this transaction.
    ///
    /// # Errors
    /// Returns stale grant/epoch, quota, missing record or storage failure.
    pub async fn restore_mcp_subscription(
        &self,
        owner: &McpOwner,
        restore: McpSubscriptionRestore,
        budget: McpSubscriptionLimits,
        now_ms: i64,
    ) -> Result<McpSubscriptionClaim, StoreError> {
        host_owner(owner)?;
        timestamp(now_ms)?;
        validate_budget(budget, &self.config.limits)?;
        self.subscription_write(owner, now_ms, move |write| write.restore(restore, budget))
            .await
    }
}
impl Write<'_> {
    fn set(
        &self,
        intent: McpSubscriptionIntent,
        budget: McpSubscriptionLimits,
    ) -> Result<McpSubscriptionClaim, StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
        } = *self;
        check_session(tx, owner, intent.session, intent.server)?;
        let id = subscription_id(owner, intent.server, &intent.uri, limits)?;
        self.desire(id, &intent)?;
        check_budget(tx, owner, budget)?;
        let record = load(tx, owner, id, limits)?.ok_or(StoreError::Corrupt)?;
        let claim = if record.session != intent.session || record.generation != owner.generation() {
            McpSubscriptionClaim::Retained(record)
        } else {
            claim(tx, owner, record, budget, now, limits)?
        };
        Ok(claim)
    }
    fn desire(&self, id: Digest, intent: &McpSubscriptionIntent) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
        } = *self;
        tx.execute("INSERT INTO mcp_resource_subscriptions(subscription_id,owner_key,server_digest,uri,session_id,generation,revision,state,gap_count) VALUES(?1,?2,?3,?4,?5,?6,1,'inactive',0) ON CONFLICT(subscription_id) DO NOTHING", params![id.to_string(),owner.key().to_string(),intent.server.to_string(),intent.uri,intent.session.to_string(),owner.generation()])?;
        let previous: Option<bool> = tx.query_row("SELECT desired FROM mcp_subscription_consumers WHERE subscription_id=?1 AND subscriber_key=?2", params![id.to_string(),intent.subscriber], |r| r.get(0)).optional()?;
        if previous != Some(intent.desired) {
            tx.execute("INSERT INTO mcp_subscription_consumers VALUES(?1,?2,?3) ON CONFLICT(subscription_id,subscriber_key) DO UPDATE SET desired=excluded.desired",params![id.to_string(),intent.subscriber,intent.desired])?;
            bump(tx, id)?;
            journal(tx, owner, id, "subscription_desire_changed", now, limits)?;
        }
        Ok(())
    }
    fn restore(
        &self,
        restore: McpSubscriptionRestore,
        budget: McpSubscriptionLimits,
    ) -> Result<McpSubscriptionClaim, StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
        } = *self;
        let McpSubscriptionRestore {
            id,
            previous_session,
            session,
        } = restore;
        let record = load(tx, owner, id, limits)?.ok_or(StoreError::Missing)?;
        check_session(tx, owner, session, record.server)?;
        check_gap(tx, &record, previous_session, session)?;
        tx.execute("UPDATE mcp_resource_subscriptions SET session_id=?2,generation=?3,state='inactive',operation_id=NULL,gap_count=?4,revision=revision+1 WHERE subscription_id=?1",params![id.to_string(),session.to_string(),owner.generation(),record.gap_count])?;
        Event {
            interaction: None,
            kind: "subscription_restoration_gap",
            now,
            payload: &Value::Array(vec![
                Value::Text(id.to_string()),
                Value::Text(previous_session.to_string()),
                Value::Text(session.to_string()),
                Value::Integer(i64::try_from(record.gap_count).map_err(|_| StoreError::Corrupt)?),
            ]),
        }
        .append(tx, owner, limits)?;
        let record = load(tx, owner, id, limits)?.ok_or(StoreError::Corrupt)?;
        let result = claim(tx, owner, record, budget, now, limits)?;
        Ok(result)
    }
}
fn check_gap(
    tx: &Db,
    record: &McpStoredSubscription,
    previous_session: Digest,
    session: Digest,
) -> Result<(), StoreError> {
    if record.session != previous_session
        || session == previous_session
        || record.state != McpSubscriptionState::Gap
    {
        return Err(StoreError::Conflict);
    }
    let old_epoch: i64 = tx.query_row(
        "SELECT epoch FROM mcp_epochs WHERE session_id=?1",
        [previous_session.to_string()],
        |r| r.get(0),
    )?;
    let new_epoch: i64 = tx.query_row(
        "SELECT epoch FROM mcp_epochs WHERE session_id=?1",
        [session.to_string()],
        |r| r.get(0),
    )?;
    if new_epoch <= old_epoch {
        return Err(StoreError::Fenced);
    }
    Ok(())
}
fn check_budget(
    db: &Db,
    owner: &McpOwner,
    budget: McpSubscriptionLimits,
) -> Result<(), StoreError> {
    let key = owner.key().to_string();
    let (resources,resource_bytes)=db.query_row("SELECT count(*),coalesce(sum(length(CAST(uri AS BLOB))+512),0) FROM mcp_resource_subscriptions WHERE owner_key=?1",[&key],usage)?;
    let (consumers,consumer_bytes)=db.query_row("SELECT count(*),coalesce(sum(length(CAST(c.subscriber_key AS BLOB))+128),0) FROM mcp_subscription_consumers c JOIN mcp_resource_subscriptions s USING(subscription_id) WHERE s.owner_key=?1",[&key],usage)?;
    let operations:i64=db.query_row("SELECT count(*) FROM mcp_subscription_operations o JOIN mcp_resource_subscriptions s USING(subscription_id) WHERE s.owner_key=?1",[&key],|r|r.get(0))?;
    let bytes = charged_bytes(resource_bytes, consumer_bytes, operations)?;
    if resources > budget.resources as i64
        || consumers > budget.consumers as i64
        || operations > budget.operations as i64
        || bytes > budget.bytes as i64
    {
        return Err(StoreError::Budget);
    }
    Ok(())
}
fn usage(row: &rusqlite::Row<'_>) -> Result<(i64, i64), rusqlite::Error> {
    Ok((row.get(0)?, row.get(1)?))
}
fn charged_bytes(
    resource_bytes: i64,
    consumer_bytes: i64,
    operations: i64,
) -> Result<i64, StoreError> {
    let bytes = resource_bytes
        .checked_add(consumer_bytes)
        .and_then(|n| operations.checked_mul(512).and_then(|m| n.checked_add(m)))
        .ok_or(StoreError::Budget)?;
    Ok(bytes)
}
fn claim(
    db: &Db,
    owner: &McpOwner,
    record: McpStoredSubscription,
    budget: McpSubscriptionLimits,
    now: i64,
    limits: &Limits,
) -> Result<McpSubscriptionClaim, StoreError> {
    let Some(action) = desired_action(&record) else {
        return Ok(McpSubscriptionClaim::Retained(record));
    };
    let (revision, id) = operation_id(&record, owner, action, limits)?;
    db.execute(
        "INSERT INTO mcp_subscription_operations VALUES(?1,?2,?3,?4,?5,?6,'uncertain')",
        params![
            id.to_string(),
            record.id.to_string(),
            record.session.to_string(),
            owner.generation(),
            action.as_str(),
            record.state.as_str()
        ],
    )?;
    db.execute("UPDATE mcp_resource_subscriptions SET state='uncertain',operation_id=?2,revision=?3 WHERE subscription_id=?1",params![record.id.to_string(),id.to_string(),revision])?;
    check_budget(db, owner, budget)?;
    journal(db, owner, record.id, "subscription_intent", now, limits)?;
    let operation = McpSubscriptionOperation {
        id,
        subscription: record.id,
        session: record.session,
        generation: owner.generation(),
        action,
    };
    Ok(McpSubscriptionClaim::Dispatch {
        record: load(db, owner, record.id, limits)?.ok_or(StoreError::Corrupt)?,
        operation,
    })
}
fn desired_action(record: &McpStoredSubscription) -> Option<McpSubscriptionAction> {
    match (record.state, record.desired_consumers > 0) {
        (McpSubscriptionState::Inactive, true) => Some(McpSubscriptionAction::Subscribe),
        (McpSubscriptionState::Active, false) => Some(McpSubscriptionAction::Unsubscribe),
        _ => None,
    }
}
fn operation_id(
    record: &McpStoredSubscription,
    owner: &McpOwner,
    action: McpSubscriptionAction,
    limits: &Limits,
) -> Result<(i64, Digest), StoreError> {
    let revision = record.revision.checked_add(1).ok_or(StoreError::Corrupt)?;
    let id = identity(
        "subscription-operation",
        vec![
            Value::Text(record.id.to_string()),
            Value::Text(record.session.to_string()),
            Value::Integer(owner.generation()),
            Value::Integer(revision),
            Value::Text(action.as_str().into()),
        ],
        limits,
    )?;
    Ok((revision, id))
}
