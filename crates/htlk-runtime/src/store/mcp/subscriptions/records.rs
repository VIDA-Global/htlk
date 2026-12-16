//! Validate resource, session and operation identities before projecting gaps.
use super::*;
impl SqliteStore {
    /// Reads one protected owner/server/URI observation after live owner validation.
    /// Epoch closure/takeover is exposed as Gap without changing desired consumers.
    ///
    /// # Errors
    /// Returns invalid keys, stale owner, corrupt metadata or storage failure.
    pub async fn mcp_subscription(
        &self,
        owner: &McpOwner,
        server: Digest,
        uri: &str,
        now_ms: i64,
    ) -> Result<Option<McpStoredSubscription>, StoreError> {
        host_owner(owner)?;
        timestamp(now_ms)?;
        validate_keys(uri, "inspection", &self.config.limits)?;
        let (owner, uri, limits) = (owner.clone(), uri.to_string(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                authority(&tx, &owner, now_ms)?;
                let record = load(
                    &tx,
                    &owner,
                    subscription_id(&owner, server, &uri, &limits)?,
                    &limits,
                )?;
                tx.commit()?;
                Ok(record)
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Enumerates a bounded protected subscription page; continuation is the final
    /// returned stable ID. Inspection performs no RPC or content acquisition.
    ///
    /// # Errors
    /// Returns invalid paging, stale owner, representation or storage failure.
    pub async fn mcp_subscriptions(
        &self,
        owner: &McpOwner,
        after: Option<Digest>,
        maximum: usize,
        now_ms: i64,
    ) -> Result<Vec<McpStoredSubscription>, StoreError> {
        host_owner(owner)?;
        timestamp(now_ms)?;
        if maximum == 0 || maximum > self.config.max_page_size {
            return Err(StoreError::Invalid);
        }
        let count = i64::try_from(maximum).map_err(|_| StoreError::Invalid)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                authority(&tx, &owner, now_ms)?;
                let result = page(&tx, &owner, after, count, &limits)?;
                tx.commit()?;
                Ok(result)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn page(
    tx: &Db,
    owner: &McpOwner,
    after: Option<Digest>,
    count: i64,
    limits: &Limits,
) -> Result<Vec<McpStoredSubscription>, StoreError> {
    let mut statement=tx.prepare("SELECT subscription_id FROM mcp_resource_subscriptions WHERE owner_key=?1 AND subscription_id>?2 ORDER BY subscription_id LIMIT ?3")?;
    let mut rows = statement.query(params![
        owner.key().to_string(),
        after.map_or_else(String::new, |v| v.to_string()),
        count
    ])?;
    let mut result = Vec::new();
    let mut bytes = 0usize;
    while let Some(row) = rows.next()? {
        let record = entry(tx, owner, row, limits)?;
        bytes = bytes
            .checked_add(record.uri.len() + 512)
            .ok_or(StoreError::Invalid)?;
        if bytes > limits.max_document_bytes {
            if result.is_empty() {
                return Err(StoreError::Invalid);
            }
            break;
        }
        result.push(record);
    }
    drop(rows);
    statement.finish();
    Ok(result)
}
fn entry(
    tx: &Db,
    owner: &McpOwner,
    row: &rusqlite::Row<'_>,
    limits: &Limits,
) -> Result<McpStoredSubscription, StoreError> {
    let id = row
        .get::<_, String>(0)?
        .parse()
        .map_err(|_| StoreError::Corrupt)?;
    let record = load(tx, owner, id, limits)?.ok_or(StoreError::Corrupt)?;
    Ok(record)
}
struct SubscriptionRow {
    server: String,
    uri: String,
    session: String,
    generation: i64,
    revision: i64,
    lifecycle: Lifecycle,
    consumers: i64,
}
struct Lifecycle {
    state: String,
    gaps: u64,
    operation: Option<String>,
    closed: bool,
}
pub(super) fn load(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    limits: &Limits,
) -> Result<Option<McpStoredSubscription>, StoreError> {
    let row=db.query_row(
        "SELECT s.server_digest,s.uri,s.session_id,s.generation,s.revision,s.state,s.gap_count,s.operation_id,e.closed,(SELECT coalesce(sum(desired),0) FROM mcp_subscription_consumers c WHERE c.subscription_id=s.subscription_id) FROM mcp_resource_subscriptions s JOIN mcp_epochs e ON e.session_id=s.session_id WHERE s.owner_key=?1 AND s.subscription_id=?2",params![owner.key().to_string(),id.to_string()],read).optional()?;
    row.map(|row| decode(db, owner, id, row, limits))
        .transpose()
}
fn read(r: &rusqlite::Row<'_>) -> Result<SubscriptionRow, rusqlite::Error> {
    Ok(SubscriptionRow {
        server: r.get(0)?,
        uri: r.get(1)?,
        session: r.get(2)?,
        generation: r.get(3)?,
        revision: r.get(4)?,
        lifecycle: read_lifecycle(r)?,
        consumers: r.get(9)?,
    })
}
fn read_lifecycle(r: &rusqlite::Row<'_>) -> Result<Lifecycle, rusqlite::Error> {
    Ok(Lifecycle {
        state: r.get(5)?,
        gaps: r.get(6)?,
        operation: r.get(7)?,
        closed: r.get(8)?,
    })
}
fn decode(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    row: SubscriptionRow,
    limits: &Limits,
) -> Result<McpStoredSubscription, StoreError> {
    let server = validate(owner, id, &row, limits)?;
    let (state, gap_count, operation) = lifecycle(db, owner, id, &row, server)?;
    let SubscriptionRow {
        uri,
        session,
        generation,
        revision,
        consumers,
        ..
    } = row;
    Ok(McpStoredSubscription {
        id,
        server,
        uri,
        session: session.parse().map_err(|_| StoreError::Corrupt)?,
        generation,
        revision,
        state,
        desired_consumers: consumers as usize,
        gap_count,
        operation,
    })
}
fn validate(
    owner: &McpOwner,
    id: Digest,
    row: &SubscriptionRow,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    let SubscriptionRow {
        server,
        uri,
        generation,
        revision,
        consumers,
        ..
    } = row;
    validate_keys(uri, "stored", limits).map_err(|_| StoreError::Corrupt)?;
    let server = server.parse().map_err(|_| StoreError::Corrupt)?;
    if id != subscription_id(owner, server, uri, limits)?
        || *revision <= 0
        || *generation <= 0
        || *generation > owner.generation()
        || !(0..=65_536).contains(consumers)
    {
        return Err(StoreError::Corrupt);
    }
    Ok(server)
}
fn lifecycle(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    row: &SubscriptionRow,
    server: Digest,
) -> Result<(McpSubscriptionState, u64, Option<Digest>), StoreError> {
    let SubscriptionRow {
        session,
        generation,
        lifecycle:
            Lifecycle {
                state,
                gaps,
                operation,
                closed,
            },
        ..
    } = row;
    check_epoch(db, owner, session, *generation, server)?;
    let mut state = McpSubscriptionState::parse(state)?;
    check_operation(db, id, session, *generation, state, operation.as_deref())?;
    let mut gap_count = *gaps;
    if (*closed || *generation != owner.generation()) && state != McpSubscriptionState::Gap {
        state = McpSubscriptionState::Gap;
        gap_count = gap_count.checked_add(1).ok_or(StoreError::Corrupt)?;
    }
    let operation = operation
        .as_ref()
        .map(|s| s.parse().map_err(|_| StoreError::Corrupt))
        .transpose()?;
    Ok((state, gap_count, operation))
}
fn check_epoch(
    db: &Db,
    owner: &McpOwner,
    session: &str,
    generation: i64,
    server: Digest,
) -> Result<(), StoreError> {
    let epoch_matches: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM mcp_epochs WHERE session_id=?1 AND owner_key=?2 AND generation=?3 AND server_digest=?4)",
        params![session,owner.key().to_string(),generation,server.to_string()],|r|r.get(0),
    )?;
    if !epoch_matches {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
fn check_operation(
    db: &Db,
    id: Digest,
    session: &str,
    generation: i64,
    state: McpSubscriptionState,
    operation: Option<&str>,
) -> Result<(), StoreError> {
    if (state == McpSubscriptionState::Uncertain) != operation.is_some() {
        return Err(StoreError::Corrupt);
    }
    if let Some(operation) = operation {
        let operation_matches: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM mcp_subscription_operations WHERE operation_id=?1 AND subscription_id=?2 AND session_id=?3 AND generation=?4 AND outcome='uncertain')",
            params![operation,id.to_string(),session,generation],|r|r.get(0),
        )?;
        if !operation_matches {
            return Err(StoreError::Corrupt);
        }
    }
    Ok(())
}
