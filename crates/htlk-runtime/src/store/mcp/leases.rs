//! Host leases and run authority share monotonic owner time and fenced epochs.
use super::*;
impl SqliteStore {
    /// Reads historical session identity under the exact owner namespace. This
    /// does not assert that a transport or its ownership lease remains live.
    ///
    /// # Errors
    /// Returns missing/cross-owner session, corruption, or storage failure.
    pub async fn mcp_session(
        &self,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<McpStoredSession, StoreError> {
        let owner = owner.clone();
        self.connection.call(move |db| -> Result<_, StoreError> {
            let (epoch, server, generation, closed): (u64, String, i64, bool) = db.query_row("SELECT epoch,server_digest,generation,closed FROM mcp_epochs WHERE owner_key=?1 AND session_id=?2", params![owner.key().to_string(), id.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).optional()?.ok_or(StoreError::Missing)?;
            if epoch == 0 { return Err(StoreError::Corrupt); }
            Ok(McpStoredSession { id, epoch, server: server.parse().map_err(|_| StoreError::Corrupt)?, generation, closed })
        }).await.map_err(StoreError::from_worker)
    }
    /// Checks current host/run ownership independently of local transport state.
    /// Run owners are checked against the actual run fence and lifetime.
    ///
    /// # Errors
    /// Returns missing/stale authority or storage failure.
    pub async fn validate_mcp_owner(
        &self,
        owner: &McpOwner,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        let owner = owner.clone();
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                authority(&tx, &owner, now_ms)?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Releases an explicitly owned host namespace. Outstanding work and spent
    /// calls remain retained; a later acquisition receives a higher generation.
    ///
    /// # Errors
    /// Returns stale or run-owned authority, or storage failure.
    pub async fn release_mcp_owner(&self, owner: &McpOwner, now_ms: i64) -> Result<(), StoreError> {
        host_owner(owner)?;
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                tx.execute(
                    "UPDATE mcp_owners SET expires_ms=?2 WHERE owner_key=?1",
                    params![owner.key().to_string(), now],
                )?;
                fact(
                    &tx,
                    &owner,
                    None,
                    "owner_released",
                    now,
                    &Value::Null,
                    &limits,
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }
    /// Acquires an unowned/expired host-session namespace. The generation increases;
    /// existing spent calls and unresolved reservations do not reset on takeover.
    ///
    /// # Errors
    /// Returns live ownership, invalid metadata/time, or storage failure.
    pub async fn acquire_mcp_owner(
        &self,
        context: &HostContext,
        name: &str,
        now_ms: i64,
        expires_ms: i64,
    ) -> Result<McpOwner, StoreError> {
        check_lease_times(now_ms, expires_ms)?;
        let prototype = McpOwner::new(
            context.clone(),
            McpOwnerScope::Host(name.into()),
            1,
            &self.config.limits,
        )
        .map_err(|_| StoreError::Invalid)?;
        let (context, name, limits) = (
            context.clone(),
            name.to_string(),
            self.config.limits.clone(),
        );
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
let (generation,now)=next_generation(&tx,prototype.key(),now_ms,expires_ms)?;
            let owner = McpOwner::new(context.clone(), McpOwnerScope::Host(name.clone()), generation, &limits).map_err(|_| StoreError::Invalid)?;
            tx.execute("INSERT INTO mcp_owners(owner_key,principal,name,generation,expires_ms,last_time_ms) VALUES(?1,?2,?3,?4,?5,?6)
                ON CONFLICT(owner_key) DO UPDATE SET generation=excluded.generation,expires_ms=excluded.expires_ms,last_time_ms=excluded.last_time_ms",
                params![owner.key().to_string(), context.principal(), name, generation, expires_ms, now])?;
            fact(&tx, &owner, None, "owner_acquired", now, &Value::Integer(expires_ms), &limits)?;
            tx.commit()?;
            Ok(owner)
        }).await.map_err(StoreError::from_worker)
    }

    /// Extends a live host lease without changing generation or shortening expiry.
    ///
    /// # Errors
    /// Returns stale ownership, invalid expiry, or storage failure.
    pub async fn renew_mcp_owner(
        &self,
        owner: &McpOwner,
        now_ms: i64,
        expires_ms: i64,
    ) -> Result<(), StoreError> {
        host_owner(owner)?;
        check_lease_times(now_ms, expires_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                extend(&tx, &owner, now, expires_ms)?;
                fact(
                    &tx,
                    &owner,
                    None,
                    "owner_renewed",
                    now,
                    &Value::Integer(expires_ms),
                    &limits,
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Allocates a durable host session epoch. This performs no transport I/O.
    ///
    /// # Errors
    /// Returns stale ownership, exhausted storage representation, or database failure.
    pub async fn open_mcp_epoch(
        &self,
        owner: &McpOwner,
        server: Digest,
        now_ms: i64,
    ) -> Result<McpStoredSession, StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                register_run_owner(&tx, &owner, now_ms, &limits)?;
                let now = authority(&tx, &owner, now_ms)?;
                let (epoch, id) = allocate(&tx, &owner, server, &limits)?;
                fact(
                    &tx,
                    &owner,
                    None,
                    "session_opened",
                    now,
                    &Value::Text(id.to_string()),
                    &limits,
                )?;
                tx.commit()?;
                Ok(McpStoredSession {
                    id,
                    epoch: epoch as u64,
                    server,
                    generation: owner.generation(),
                    closed: false,
                })
            })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Closes an exact host epoch without erasing interactions or proving their
    /// effects were undone. Old-generation cleanup cannot close a new epoch.
    ///
    /// # Errors
    /// Returns stale ownership/session or storage failure.
    pub async fn close_mcp_epoch(
        &self,
        owner: &McpOwner,
        session: Digest,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                session_authority(&tx, &owner, session, false)?;
                let changed = tx.execute(
                    "UPDATE mcp_epochs SET closed=1 WHERE session_id=?1 AND closed=0",
                    [session.to_string()],
                )?;
                if changed != 0 {
                    fact(
                        &tx,
                        &owner,
                        None,
                        "session_closed",
                        now,
                        &Value::Text(session.to_string()),
                        &limits,
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn allocate(
    tx: &Db,
    owner: &McpOwner,
    server: Digest,
    limits: &Limits,
) -> Result<(i64, Digest), StoreError> {
    let namespace: String = tx.query_row(
        "SELECT namespace FROM runtime_identity WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO mcp_epochs(owner_key,generation,server_digest) VALUES(?1,?2,?3)",
        params![
            owner.key().to_string(),
            owner.generation(),
            server.to_string()
        ],
    )?;
    let epoch = tx.last_insert_rowid();
    let id = identity(
        "session",
        vec![
            Value::Text(namespace),
            Value::Text(owner.key().to_string()),
            Value::Text(server.to_string()),
            Value::Integer(epoch),
        ],
        limits,
    )?;
    tx.execute(
        "UPDATE mcp_epochs SET session_id=?2 WHERE epoch=?1",
        params![epoch, id.to_string()],
    )?;
    Ok((epoch, id))
}
fn extend(tx: &Db, owner: &McpOwner, now: i64, expires_ms: i64) -> Result<(), StoreError> {
    let old: i64 = tx.query_row(
        "SELECT expires_ms FROM mcp_owners WHERE owner_key=?1",
        [owner.key().to_string()],
        |r| r.get(0),
    )?;
    if expires_ms <= now || expires_ms < old {
        return Err(StoreError::Invalid);
    }
    tx.execute(
        "UPDATE mcp_owners SET expires_ms=?2,last_time_ms=?3 WHERE owner_key=?1",
        params![owner.key().to_string(), expires_ms, now],
    )?;
    Ok(())
}
fn next_generation(
    tx: &Db,
    key: Digest,
    now_ms: i64,
    expires_ms: i64,
) -> Result<(i64, i64), StoreError> {
    let previous: Option<(i64, i64, i64)> = tx
        .query_row(
            "SELECT generation,expires_ms,last_time_ms FROM mcp_owners WHERE owner_key=?1",
            [key.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let now = now_ms.max(previous.map_or(0, |p| p.2));
    if previous.is_some_and(|p| p.1 > now) {
        return Err(StoreError::Fenced);
    }
    if expires_ms <= now {
        return Err(StoreError::Invalid);
    }
    let generation = previous
        .map_or(0, |p| p.0)
        .checked_add(1)
        .ok_or(StoreError::Invalid)?;
    Ok((generation, now))
}
struct Lease {
    principal: String,
    name: String,
    generation: i64,
    expiry: i64,
    last: i64,
}
fn lease(db: &Db, owner: &McpOwner) -> Result<Lease, StoreError> {
    db.query_row("SELECT principal,name,generation,expires_ms,last_time_ms FROM mcp_owners WHERE owner_key=?1",[owner.key().to_string()],|r|Ok(Lease{principal:r.get(0)?,name:r.get(1)?,generation:r.get(2)?,expiry:r.get(3)?,last:r.get(4)?})).optional()?.ok_or(StoreError::Missing)
}
fn lifetime(
    db: &Db,
    owner: &McpOwner,
    row: &Lease,
    observed: i64,
) -> Result<(i64, i64), StoreError> {
    let mut now = observed.max(row.last);
    let expiry = if let McpOwnerScope::Run(run) = owner.scope() {
        let header = load_header(db, run)?;
        now = now.max(header.last_time_ms);
        if header.fence != owner.generation() || header.status.is_terminal() {
            return Err(StoreError::Fenced);
        }
        header.expires_at_ms.ok_or(StoreError::Fenced)?
    } else {
        row.expiry
    };
    Ok((now, expiry))
}
pub(super) fn authority(db: &Db, owner: &McpOwner, observed: i64) -> Result<i64, StoreError> {
    let name = match owner.scope() {
        McpOwnerScope::Host(name) => name.as_str(),
        McpOwnerScope::Run(run) => run.as_str(),
    };
    let row = lease(db, owner)?;
    let (now, expiry) = lifetime(db, owner, &row, observed)?;
    if row.principal != owner.host().principal()
        || row.name != name
        || row.generation != owner.generation()
        || now >= expiry
    {
        return Err(StoreError::Fenced);
    }
    db.execute(
        "UPDATE mcp_owners SET last_time_ms=?2 WHERE owner_key=?1",
        params![owner.key().to_string(), now],
    )?;
    Ok(now)
}
pub(super) fn host_owner(owner: &McpOwner) -> Result<(), StoreError> {
    if matches!(owner.scope(), McpOwnerScope::Host(_)) {
        Ok(())
    } else {
        Err(StoreError::Invalid)
    }
}
fn register_run_owner(
    db: &Db,
    owner: &McpOwner,
    observed: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    let McpOwnerScope::Run(run) = owner.scope() else {
        return Ok(());
    };
    let header = load_header(db, run)?;
    let now = observed.max(header.last_time_ms);
    if header.fence != owner.generation()
        || header.status.is_terminal()
        || header.expires_at_ms.is_none_or(|expiry| now >= expiry)
    {
        return Err(StoreError::Fenced);
    }
    check_principal(db, owner, run, &header, limits)?;
    let previous: Option<i64> = db
        .query_row(
            "SELECT generation FROM mcp_owners WHERE owner_key=?1",
            [owner.key().to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if previous.is_some_and(|generation| generation > owner.generation()) {
        return Err(StoreError::Fenced);
    }
    db.execute("INSERT INTO mcp_owners(owner_key,principal,name,generation,expires_ms,last_time_ms) VALUES(?1,?2,?3,?4,?5,?6)
        ON CONFLICT(owner_key) DO UPDATE SET generation=excluded.generation,expires_ms=excluded.expires_ms,last_time_ms=max(last_time_ms,excluded.last_time_ms)",
        params![owner.key().to_string(), owner.host().principal(), run.as_str(), owner.generation(), header.expires_at_ms, now])?;
    Ok(())
}
fn check_principal(
    db: &Db,
    owner: &McpOwner,
    run: &RunId,
    header: &RunHeader,
    limits: &Limits,
) -> Result<(), StoreError> {
    let mut statement = db.prepare(
        "SELECT payload FROM records WHERE run_id=?1 AND family='scope' AND record_id=?2",
    )?;
    let mut rows = statement.query(params![run.as_str(), header.root_scope.to_string()])?;
    let row = rows.next()?.ok_or(StoreError::Missing)?;
    let scope = cbor::decode(
        row.get_ref(0)?.as_blob().map_err(|_| StoreError::Corrupt)?,
        limits,
    )?;
    if map(&scope)?.get("principal") != Some(&Value::Text(owner.host().principal().into())) {
        return Err(StoreError::Fenced);
    }
    drop(rows);
    statement.finish();
    Ok(())
}
pub(super) fn session_authority(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    open: bool,
) -> Result<(), StoreError> {
    let row: (String, i64, bool) = db
        .query_row(
            "SELECT owner_key,generation,closed FROM mcp_epochs WHERE session_id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(StoreError::Missing)?;
    if row.0 != owner.key().to_string() || row.1 != owner.generation() || (open && row.2) {
        return Err(StoreError::Fenced);
    }
    Ok(())
}
