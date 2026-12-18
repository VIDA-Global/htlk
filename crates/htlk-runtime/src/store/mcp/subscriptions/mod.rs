//! Subscription transactions verify owner and epoch authority independently.
//! Claims are uncertain before RPC dispatch, including abandoned futures.
mod intent;
mod records;
mod settlement;
#[cfg(all(test, feature = "sqlite"))]
mod tests;
use super::*;
use records::load;

/// Validated cumulative subscription-row and per-command transition bounds.
/// Tombstones and operation evidence count toward the quotas; eviction never
/// authorizes a retry. Byte accounting covers keys and fixed row allowances,
/// independently of SQLite file overhead and the owner's lifecycle journal.
#[derive(Clone, Copy, Debug)]
pub struct McpSubscriptionLimits {
    resources: usize,
    consumers: usize,
    operations: usize,
    bytes: usize,
    transitions: usize,
}

impl McpSubscriptionLimits {
    /// Checks positive finite quotas; byte limits are also checked against the store.
    ///
    /// # Errors
    /// Returns invalid input for zero or unrepresentable bounds.
    pub fn new(
        resources: usize,
        consumers: usize,
        operations: usize,
        bytes: usize,
        transitions: usize,
    ) -> Result<Self, StoreError> {
        Self::with_ceiling(resources, consumers, operations, bytes, transitions, 65_536)
    }

    /// Selects an inventory ceiling within the durable consumer representation.
    ///
    /// # Errors
    /// Returns invalid input for zero or unrepresentable bounds.
    pub fn with_ceiling(
        resources: usize,
        consumers: usize,
        operations: usize,
        bytes: usize,
        transitions: usize,
        ceiling: usize,
    ) -> Result<Self, StoreError> {
        if consumers > 65_536
            || [resources, consumers, operations, transitions]
                .into_iter()
                .any(|n| n == 0 || n > ceiling || n > isize::MAX as usize)
            || bytes == 0
            || bytes > isize::MAX as usize
        {
            return Err(StoreError::Invalid);
        }
        Ok(Self {
            resources,
            consumers,
            operations,
            bytes,
            transitions,
        })
    }

    /// Maximum RPC transitions performed by one explicitly invoked host command.
    pub fn transitions(&self) -> usize {
        self.transitions
    }
}

/// Immutable subscriber-keyed desire. Construction validates representation;
/// transactional admission separately validates actual owner, server, and epoch.
#[derive(Clone)]
pub struct McpSubscriptionIntent {
    session: Digest,
    server: Digest,
    uri: String,
    subscriber: String,
    desired: bool,
}

impl McpSubscriptionIntent {
    /// Creates bounded nonempty URI/subscriber keys, preserving their exact text.
    /// URIs are never expanded or fetched during validation.
    ///
    /// # Errors
    /// Returns invalid input for empty or oversized metadata.
    pub fn new(
        session: Digest,
        server: Digest,
        uri: String,
        subscriber: String,
        desired: bool,
        limits: &Limits,
    ) -> Result<Self, StoreError> {
        validate_keys(&uri, &subscriber, limits)?;
        Ok(Self {
            session,
            server,
            uri,
            subscriber,
            desired,
        })
    }
}

/// Remote state observed for one URI. Desired local consumers are independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpSubscriptionState {
    /// A positive unsubscribe acknowledgement, or no subscribe was sent.
    Inactive,
    /// A positive subscribe acknowledgement in the still-live epoch.
    Active,
    /// A unique operation claim may have been sent; never blindly repeat it.
    Uncertain,
    /// The previous epoch closed or its owner generation was superseded.
    Gap,
}

impl McpSubscriptionState {
    fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "inactive" => Ok(Self::Inactive),
            "active" => Ok(Self::Active),
            "uncertain" => Ok(Self::Uncertain),
            "gap" => Ok(Self::Gap),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Active => "active",
            Self::Uncertain => "uncertain",
            Self::Gap => "gap",
        }
    }
}

/// Remote action bound to an immutable persisted operation identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpSubscriptionAction {
    /// Begin remote monitoring for a URI with one or more desired consumers.
    Subscribe,
    /// End remote monitoring after the final consumer releases its intent.
    Unsubscribe,
}

impl McpSubscriptionAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Subscribe => "subscribe",
            Self::Unsubscribe => "unsubscribe",
        }
    }

    fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "subscribe" => Ok(Self::Subscribe),
            "unsubscribe" => Ok(Self::Unsubscribe),
            _ => Err(StoreError::Corrupt),
        }
    }
}

/// Protected subscription observation. Debug excludes URI and subscriber keys.
#[derive(Clone)]
pub struct McpStoredSubscription {
    id: Digest,
    server: Digest,
    uri: String,
    session: Digest,
    generation: i64,
    revision: i64,
    state: McpSubscriptionState,
    desired_consumers: usize,
    gap_count: u64,
    operation: Option<Digest>,
}

impl McpStoredSubscription {
    /// Stable owner/server/URI identity, independent of transport epoch.
    pub fn id(&self) -> Digest {
        self.id
    }

    /// Exact compound server digest.
    pub fn server(&self) -> Digest {
        self.server
    }

    /// Protected exact resource URI; inspection does not fetch content.
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// Last targeted transport epoch identity, retained across disconnects.
    pub fn session(&self) -> Digest {
        self.session
    }

    /// Generation that last targeted the remote state.
    pub fn generation(&self) -> i64 {
        self.generation
    }

    /// Optimistic record revision, including subscriber desire changes.
    pub fn revision(&self) -> i64 {
        self.revision
    }

    /// Effective remote state; closed/superseded epochs are always gaps.
    pub fn state(&self) -> McpSubscriptionState {
        self.state
    }

    /// Number of distinct currently desired local consumer keys.
    pub fn desired_consumers(&self) -> usize {
        self.desired_consumers
    }

    /// Observed epoch delivery gaps. Zero never asserts server replay guarantees.
    pub fn gap_count(&self) -> u64 {
        self.gap_count
    }

    /// Latest possibly-sent operation, absent after a settled acknowledgement.
    pub fn operation(&self) -> Option<Digest> {
        self.operation
    }

    /// Whether current desired intent and known remote state agree.
    pub fn converged(&self) -> bool {
        matches!(
            (self.desired_consumers > 0, self.state),
            (true, McpSubscriptionState::Active) | (false, McpSubscriptionState::Inactive)
        )
    }
}

impl fmt::Debug for McpStoredSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpStoredSubscription")
            .field("id", &self.id)
            .field("state", &self.state)
            .field("desired_consumers", &self.desired_consumers)
            .field("gap_count", &self.gap_count)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

/// An unforgeable-by-construction operation claim. Its identity and all metadata
/// are independently rechecked against persisted facts during acknowledgement.
#[derive(Clone, Debug)]
pub struct McpSubscriptionOperation {
    id: Digest,
    subscription: Digest,
    session: Digest,
    generation: i64,
    action: McpSubscriptionAction,
}

impl McpSubscriptionOperation {
    /// Durable exact attempt identity; it is not a remote idempotency guarantee.
    pub fn id(&self) -> Digest {
        self.id
    }

    /// Exact admitted protocol action.
    pub fn action(&self) -> McpSubscriptionAction {
        self.action
    }

    /// Session epoch to which this claim is bound.
    pub fn session(&self) -> Digest {
        self.session
    }
}

/// Only Dispatch authorizes a new remote request. Existing uncertainty never does.
#[derive(Debug)]
pub enum McpSubscriptionClaim {
    /// Intent and unique operation were committed before this claim was returned.
    Dispatch {
        /// Protected observation after committing the possibly-sent operation.
        record: McpStoredSubscription,
        /// Exact one-time local dispatch claim.
        operation: McpSubscriptionOperation,
    },
    /// No new request is permitted; inspect state for convergence, uncertainty/gap.
    Retained(McpStoredSubscription),
}

/// Trusted observed delivery fact. Correlated RPC errors remain uncertain because
/// the protocol does not prove they left subscription state unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpSubscriptionOutcome {
    /// A valid positive protocol acknowledgement was observed.
    Acknowledged,
    /// The request was definitely not sent.
    NotSent,
    /// It may have been sent or its remote state remains unknown.
    Uncertain,
}

impl McpSubscriptionOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Acknowledged => "acknowledged",
            Self::NotSent => "not_sent",
            Self::Uncertain => "uncertain",
        }
    }
}

/// Explicitly selected resource and exact epoch transition authorized by the host.
#[derive(Clone, Copy, Debug)]
pub struct McpSubscriptionRestore {
    /// Selected durable subscription.
    pub id: Digest,
    /// Previously observed session for this resource.
    pub previous_session: Digest,
    /// New live session for the same server.
    pub session: Digest,
}

impl SqliteStore {
    async fn subscription_write<R: Send + 'static>(
        &self,
        owner: &McpOwner,
        now_ms: i64,
        apply: impl FnOnce(Write<'_>) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = authority(&tx, &owner, now_ms)?;
                let result = apply(Write {
                    tx: &tx,
                    owner: &owner,
                    now,
                    limits: &limits,
                })?;
                tx.commit()?;
                Ok(result)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}

struct Write<'a> {
    tx: &'a Db,
    owner: &'a McpOwner,
    now: i64,
    limits: &'a Limits,
}

impl Write<'_> {
    fn current(&self, id: Digest, session: Digest) -> Result<McpStoredSubscription, StoreError> {
        let Self { tx, owner, limits, .. } = *self;
        let record = load(tx, owner, id, limits)?.ok_or(StoreError::Missing)?;
        check_session(tx, owner, session, record.server)?;
        if record.session != session || record.generation != owner.generation() {
            return Err(StoreError::Fenced);
        }
        Ok(record)
    }
}

fn validate_keys(uri: &str, subscriber: &str, limits: &Limits) -> Result<(), StoreError> {
    if uri.is_empty()
        || subscriber.is_empty()
        || uri.len() > limits.max_document_bytes / 8
        || subscriber.len() > limits.max_document_bytes / 8
    {
        return Err(StoreError::Invalid);
    }
    cbor::encode(
        &Value::Array(vec![
            Value::Text(uri.into()),
            Value::Text(subscriber.into()),
        ]),
        limits,
    )?;
    Ok(())
}

fn validate_budget(budget: McpSubscriptionLimits, limits: &Limits) -> Result<(), StoreError> {
    if budget.bytes > limits.max_document_bytes {
        Err(StoreError::Invalid)
    } else {
        Ok(())
    }
}

fn subscription_id(
    owner: &McpOwner,
    server: Digest,
    uri: &str,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    identity(
        "resource-subscription",
        vec![
            Value::Text(owner.key().to_string()),
            Value::Text(server.to_string()),
            Value::Text(uri.into()),
        ],
        limits,
    )
}

fn check_session(
    db: &Db,
    owner: &McpOwner,
    session: Digest,
    server: Digest,
) -> Result<(), StoreError> {
    session_authority(db, owner, session, true)?;
    let actual: String = db.query_row(
        "SELECT server_digest FROM mcp_epochs WHERE session_id=?1",
        [session.to_string()],
        |r| r.get(0),
    )?;
    if actual != server.to_string() {
        return Err(StoreError::Fenced);
    }
    Ok(())
}

fn bump(db: &Db, id: Digest) -> Result<(), StoreError> {
    db.execute(
        "UPDATE mcp_resource_subscriptions SET revision=revision+1 WHERE subscription_id=?1",
        [id.to_string()],
    )?;
    Ok(())
}

fn journal(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    kind: &str,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    Event {
        interaction: None,
        kind,
        now,
        payload: &Value::Text(id.to_string()),
    }
    .append(db, owner, limits)
}
