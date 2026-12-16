//! Transactional host-session ownership and client-work facts. As with the other
//! store APIs, these are trusted infrastructure, not authenticated frontend APIs.
mod decode;
mod history;
mod journal;
use decode::interaction;
use journal::Event;
mod replies;
pub use replies::{McpLateEvidence, McpReplySubmission};
use replies::{late_reply, validate_reply, validate_work_reply};
mod ingress;
pub use ingress::McpInteractionIngress;
mod leases;
use super::*;
use crate::store::db::Connection as Db;
use crate::{
    HostContext,
    mcp::client::{McpOperationOrigin, McpOwner, McpOwnerScope, McpRequestId, McpWorkDelivery},
    records::SecurityLabels,
};
pub(super) use history::run_metadata;
use htlk_executable::{JsonDocument, digest::hash_bytes};
use leases::{authority, host_owner, session_authority};
mod run;
mod tasks;
pub use tasks::*;
mod remote;
pub use remote::*;
mod subscriptions;
mod url;
pub use subscriptions::{
    McpStoredSubscription, McpSubscriptionAction, McpSubscriptionClaim, McpSubscriptionIntent,
    McpSubscriptionLimits, McpSubscriptionOperation, McpSubscriptionOutcome, McpSubscriptionState,
};

/// Durable session identity. Epochs never repeat within a store, and the session
/// digest includes the store namespace as well as owner and server identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpStoredSession {
    /// Stable identity for this exact session epoch.
    pub id: Digest,
    /// Monotonic database epoch number.
    pub epoch: u64,
    /// Exact compound server digest.
    pub server: Digest,
    /// Generation that opened this epoch.
    pub generation: i64,
    /// Explicitly closed transport epoch; reopening uses a different identity.
    pub closed: bool,
}

/// Durable callback protocol state. Underlying work delivery is separate: even a
/// recorded error reply can leave model work uncertain. Neither permits redispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpWorkState {
    /// Received but no host work has been dispatched.
    Pending,
    /// Host work may have been dispatched; no result is durably known.
    Intent,
    /// A complete protected reply has been recorded before transmission.
    Result,
    /// Local cancellation committed; outstanding work may still be uncertain.
    Cancelled,
}
impl McpWorkState {
    fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "pending" => Ok(Self::Pending),
            "intent" => Ok(Self::Intent),
            "result" => Ok(Self::Result),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(StoreError::Corrupt),
        }
    }
}

/// Protected stored callback facts. Values are intentionally absent from Debug.
#[derive(Clone)]
pub struct McpStoredInteraction {
    /// Trusted native child-RPC parent, never inferred from server metadata.
    pub parent_interaction: Option<Digest>,
    /// Persisted interaction ancestry depth; top-level callbacks have depth one.
    pub depth: usize,
    /// Independently checked originating run operation, absent for host/root services.
    pub origin: Option<McpOperationOrigin>,
    /// Stable identity derived from session and typed server request ID.
    pub id: Digest,
    /// Session epoch identity; not a remote handle or restoration permission.
    pub session: Digest,
    /// Canonical request identity for duplicate/conflicting message checks.
    pub request_digest: Digest,
    /// Exact original request-byte digest, independent of canonical JSON identity.
    pub raw_digest: Digest,
    /// Original admitted wire request bytes.
    pub request: Vec<u8>,
    /// Unioned immutable request/result protection.
    pub labels: SecurityLabels,
    /// Owner generation that admitted this work.
    pub generation: i64,
    /// Optimistic-concurrency revision.
    pub revision: i64,
    /// Current durable work state.
    pub state: McpWorkState,
    /// Underlying work completion, independent of callback reply transmission.
    pub work_delivery: McpWorkDelivery,
    /// Absolute callback deadline.
    pub deadline_ms: i64,
    /// Whether a possibly dispatched work reservation remains outstanding.
    pub outstanding: bool,
    /// Whether this interaction committed a spent call before host dispatch.
    pub call_charged: bool,
    /// Exact saved reply, including result/error envelope, before transmission.
    pub reply: Option<Vec<u8>>,
    /// Hash of the saved reply, independent of delivery acknowledgement.
    pub reply_digest: Option<Digest>,
    /// Optional host-supplied usage receipt; absence is unknown usage, not zero.
    pub usage: Option<Value>,
    /// Number of attempts to send this same saved reply.
    pub send_attempts: u64,
    /// Transport accepted a reply; this does not prove application consumption.
    pub transport_accepted: bool,
    /// Explicitly reconciled late evidence for uncertain work. This releases only
    /// concurrency; it cannot publish a reply or refund the spent call.
    pub settlement_digest: Option<Digest>,
}
impl fmt::Debug for McpStoredInteraction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpStoredInteraction")
            .field("id", &self.id)
            .field("state", &self.state)
            .field("revision", &self.revision)
            .field("outstanding", &self.outstanding)
            .finish_non_exhaustive()
    }
}

/// A work claim distinguishes first dispatch authority from existing work. Only
/// `Started` permits calling a handler. `Existing(Intent)` requires reconciliation.
#[derive(Debug)]
pub enum McpWorkClaim {
    /// Work intent and its budget reservation were committed by this call.
    Started(McpStoredInteraction),
    /// This interaction already has work/terminal facts; never dispatch it again.
    Existing(McpStoredInteraction),
}

/// One immutable journal fact; consumers resume from its sequence number.
#[derive(Clone, Debug)]
pub struct McpJournalFact {
    /// Exact interaction affected, absent for owner/session lifecycle facts.
    pub interaction_id: Option<Digest>,
    /// Store-monotonic sequence; gaps between an owner's facts are permitted.
    pub sequence: i64,
    /// Event type without protected request/result bytes.
    pub kind: String,
    /// Committing ownership generation.
    pub generation: i64,
    /// Trusted monotonic commit time.
    pub timestamp_ms: i64,
    /// Bounded event data. Applications must preserve the source record protection.
    pub payload: Value,
}

/// Cumulative host client-work accounting, retained across ownership generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpOwnerUsage {
    /// Calls whose work intent was committed; never refunded on cancellation.
    pub calls_spent: u64,
    /// Work without a durably accepted completion, including uncertain cancellation.
    pub outstanding: u64,
}

/// Protected late reply evidence. Retention neither accepts the result nor releases
/// an uncertain work reservation. The service must authorize its labels before use.
#[derive(Clone)]
pub struct McpLateReply {
    /// Evidence identity binding bytes, work delivery, and usage observation.
    pub digest: Digest,
    /// Exact original reply-byte digest.
    pub raw_digest: Digest,
    /// Underlying work evidence; uncertainty cannot settle a reservation.
    pub work_delivery: McpWorkDelivery,
    /// Usage observed with this late result, independently of the original reply.
    pub usage: Option<Value>,
    /// Complete bounded reply bytes.
    pub reply: Vec<u8>,
    /// Union of original and late-result protection.
    pub labels: SecurityLabels,
}
impl fmt::Debug for McpLateReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpLateReply")
            .field("digest", &self.digest)
            .field("bytes", &self.reply.len())
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Enumerates a bounded page of interaction identities without loading values.
    /// The host service independently authorizes each selected record.
    ///
    /// # Errors
    /// Returns invalid paging bounds, corruption, or storage failure.
    pub async fn mcp_interaction_ids(
        &self,
        owner: &McpOwner,
        after: Option<Digest>,
        page_size: usize,
    ) -> Result<Vec<Digest>, StoreError> {
        let count = self.page_size(page_size)?;
        let key = owner.key().to_string();
        self.connection.call(move |db| -> Result<_, StoreError> {
            let mut statement = db.prepare("SELECT interaction_id FROM mcp_interactions WHERE owner_key=?1 AND interaction_id>?2 ORDER BY interaction_id LIMIT ?3")?;
            let mut rows = statement.query(params![key, after.map_or_else(String::new, |id| id.to_string()), count])?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? { ids.push(row.get::<_, String>(0)?.parse().map_err(|_| StoreError::Corrupt)?); }
            Ok(ids)
        }).await.map_err(StoreError::from_worker)
    }
    /// Computes the bounded identity of a server request without reading values or
    /// granting authority. The receive transaction independently uses this domain.
    ///
    /// # Errors
    /// Returns representation limits.
    pub fn mcp_interaction_id(
        &self,
        session: Digest,
        request: &McpRequestId,
    ) -> Result<Digest, StoreError> {
        identity(
            "interaction",
            vec![Value::Text(session.to_string()), request.to_value()],
            &self.config.limits,
        )
    }

    /// Reads only callback control state, without loading request/result values.
    ///
    /// # Errors
    /// Returns corrupt state or storage failure; an absent interaction returns None.
    pub async fn mcp_interaction_state(
        &self,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<Option<McpWorkState>, StoreError> {
        let owner = owner.clone();
        self.connection.call(move |db| -> Result<_, StoreError> {
            let value: Option<String> = db.query_row("SELECT state FROM mcp_interactions WHERE owner_key=?1 AND interaction_id=?2", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
            value.map(|value| McpWorkState::parse(&value)).transpose()
        }).await.map_err(StoreError::from_worker)
    }

    /// Atomically reserves a host call and concurrency before first dispatch.
    /// Existing intents/results never grant another dispatch, even after restart.
    ///
    /// # Errors
    /// Returns stale authority, expired interaction, exhausted budget or store failure.
    pub async fn begin_mcp_work(
        &self,
        owner: &McpOwner,
        id: Digest,
        now_ms: i64,
        maximum_calls: u64,
        maximum_concurrency: u64,
    ) -> Result<McpWorkClaim, StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = authority(&tx, &owner, now_ms)?;
            let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            if old.state != McpWorkState::Pending { tx.commit()?; return Ok(McpWorkClaim::Existing(old)); }
            session_authority(&tx, &owner, old.session, true)?;
            if now >= old.deadline_ms { return Err(StoreError::Deadline(FailureCode::Timeout)); }
            let totals = checked_usage(&tx, &owner)?;
            let (calls, outstanding) = (totals.calls_spent as i64, totals.outstanding as i64);
            if calls as u64 >= maximum_calls || outstanding as u64 >= maximum_concurrency { return Err(StoreError::Budget); }
            run::reserve(&tx, &owner, &old, now, &limits)?;
            let calls = calls.checked_add(1).ok_or(StoreError::Invalid)?;
            let outstanding = outstanding.checked_add(1).ok_or(StoreError::Invalid)?;
            tx.execute("UPDATE mcp_owners SET calls_spent=?2,outstanding=?3 WHERE owner_key=?1", params![owner.key().to_string(), calls, outstanding])?;
            tx.execute("UPDATE mcp_interactions SET state='intent',work_delivery='uncertain',outstanding=1,call_charged=1,revision=revision+1 WHERE interaction_id=?1", [id.to_string()])?;
            Event{interaction: Some(id),kind: "work_intent",now,payload: &Value::Integer(calls)}.append(&tx,&owner,&limits)?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            tx.commit()?; Ok(McpWorkClaim::Started(record))
        }).await.map_err(StoreError::from_worker)
    }

    /// Claims the single actual host operation covered by an interaction's already
    /// committed reservation. The protected descriptor records host routing/input
    /// evidence, never server authority. A second claim cannot dispatch again.
    ///
    /// # Errors
    /// Returns stale ownership/session, expiry, cancellation, an existing claim,
    /// missing accounting or invalid bounded evidence.
    pub async fn claim_mcp_host_operation(
        &self,
        owner: &McpOwner,
        id: Digest,
        labels: SecurityLabels,
        descriptor: JsonDocument,
        now_ms: i64,
    ) -> Result<Digest, StoreError> {
        timestamp(now_ms)?;
        if descriptor.as_bytes().len() > self.config.limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = authority(&tx, &owner, now_ms)?;
            let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            session_authority(&tx, &owner, old.session, true)?;
            if old.generation != owner.generation() { return Err(StoreError::Fenced); }
            if old.state != McpWorkState::Intent || !old.call_charged || !old.outstanding { return Err(StoreError::Terminal); }
            if now >= old.deadline_ms { return Err(StoreError::Deadline(FailureCode::Timeout)); }
            checked_usage(&tx, &owner)?;
            let request = JsonDocument::new(&old.request, &limits).map_err(|_| StoreError::Corrupt)?;
            let Value::Text(method) = field(map(request.value())?, "method")? else { return Err(StoreError::Corrupt); };
            run::admit(&tx, &owner, old.session, old.origin.as_ref(), method, old.labels.clone(), old.deadline_ms, now, &limits)?;
            let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='host_operation_claim')", params![owner.key().to_string(), id.to_string()], |row| row.get(0))?;
            if claimed { return Err(StoreError::Conflict); }
            let protection = old.labels.union(&labels, &limits).map_err(|_| StoreError::Invalid)?;
            let protection = cbor::encode(&protection.to_value(&limits).map_err(|_| StoreError::Invalid)?, &limits)?;
            if protection.len() > limits.max_document_bytes / 8 { return Err(StoreError::Invalid); }
            tx.execute("UPDATE mcp_interactions SET protection=?2,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), protection])?;
            let receipt = JsonDocument::from_value(&Value::Array(vec![Value::Text("htlk.mcp-host-work/1".into()), Value::Text(id.to_string()), Value::Text(old.request_digest.to_string())]), &limits).map_err(|_| StoreError::Invalid)?.digest();
            Event{interaction: Some(id),kind: "host_operation_claim",now,payload: &Value::Array(vec![Value::Text(receipt.to_string()), descriptor.value().clone()])}.append(&tx,&owner,&limits)?;
            tx.commit()?;
            Ok(receipt)
        }).await.map_err(StoreError::from_worker)
    }

    pub(crate) async fn claim_mcp_native_operation(
        &self,
        owner: &McpOwner,
        id: Digest,
        claim: Digest,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = authority(&tx, &owner, now_ms)?;
            let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            session_authority(&tx, &owner, old.session, true)?;
            if old.generation != owner.generation() || old.state != McpWorkState::Intent || !old.outstanding { return Err(StoreError::Fenced); }
            if now >= old.deadline_ms { return Err(StoreError::Deadline(FailureCode::Timeout)); }
            let payload: Vec<u8> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='host_operation_claim'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?.ok_or(StoreError::Missing)?;
            let Value::Array(values) = cbor::decode(&payload, &limits)? else { return Err(StoreError::Corrupt); };
            if values.first() != Some(&Value::Text(claim.to_string())) { return Err(StoreError::Fenced); }
            let existing: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_intent')", params![owner.key().to_string(), id.to_string()], |row| row.get(0))?;
            if existing { return Err(StoreError::Conflict); }
            let request = JsonDocument::new(&old.request, &limits).map_err(|_| StoreError::Corrupt)?;
            let Value::Text(method) = field(map(request.value())?, "method")? else { return Err(StoreError::Corrupt); };
            run::admit(&tx, &owner, old.session, old.origin.as_ref(), method, old.labels.clone(), old.deadline_ms, now, &limits)?;
            Event{interaction: Some(id),kind: "native_operation_intent",now,payload: &Value::Text(claim.to_string())}.append(&tx,&owner,&limits)?;
            tx.commit()?; Ok(())
        }).await.map_err(StoreError::from_worker)
    }

    pub(crate) async fn retain_mcp_native_outcome(
        &self,
        owner: &McpOwner,
        id: Digest,
        payload: Value,
        labels: SecurityLabels,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        if cbor::encode(&payload, &limits)?.len() > limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_intent')", params![owner.key().to_string(), id.to_string()], |row| row.get(0))?;
            if !claimed { return Err(StoreError::Missing); }
            let protection = record.labels.union(&labels, &limits).map_err(|_| StoreError::Invalid)?;
            let protection = cbor::encode(&protection.to_value(&limits).map_err(|_| StoreError::Invalid)?, &limits)?;
            if protection.len() > limits.max_document_bytes / 8 { return Err(StoreError::Invalid); }
            tx.execute("UPDATE mcp_interactions SET protection=?2,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), protection])?;
            let old: Option<Vec<u8>> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_outcome'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
            if let Some(old) = old {
                if cbor::decode(&old, &limits)? != payload { return Err(StoreError::Conflict); }
            } else { Event{interaction: Some(id),kind: "native_operation_outcome",now: now_ms,payload: &payload}.append(&tx,&owner,&limits)?; }
            tx.commit()?; Ok(())
        }).await.map_err(StoreError::from_worker)
    }

    pub(crate) async fn mcp_host_work_evidence(
        &self,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<
        (
            McpStoredInteraction,
            Option<crate::mcp::client::McpHostWorkEvidence>,
        ),
        StoreError,
    > {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction()?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            let claim: Option<Vec<u8>> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='host_operation_claim'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
            let Some(claim) = claim else { return Ok((record, None)); };
            let Value::Array(claim) = cbor::decode(&claim, &limits)? else { return Err(StoreError::Corrupt); };
            let [Value::Text(id_text), descriptor] = claim.as_slice() else { return Err(StoreError::Corrupt); };
            let outcome: Option<Vec<u8>> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_outcome'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
            let evidence = crate::mcp::client::McpHostWorkEvidence { claim_id: id_text.parse().map_err(|_| StoreError::Corrupt)?, descriptor: descriptor.clone(), native_outcome: outcome.map(|bytes| cbor::decode(&bytes, &limits)).transpose()? };
            tx.commit()?;
            Ok((record, Some(evidence)))
        }).await.map_err(StoreError::from_worker)
    }

    pub(crate) async fn mcp_work_outcome(
        &self,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<(McpStoredInteraction, Option<McpLateReply>), StoreError> {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction()?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            let evidence = if let Some(digest) = record.settlement_digest {
                let mut statement = tx.prepare("SELECT digest,reply,protection,raw_digest,work_delivery,usage FROM mcp_late_results WHERE interaction_id=?1 AND digest=?2")?;
                let mut rows = statement.query(params![id.to_string(), digest.to_string()])?;
                Some(late_reply(rows.next()?.ok_or(StoreError::Corrupt)?, id, &record.request, &limits)?)
            } else { None };
            tx.commit()?;
            Ok((record, evidence))
        }).await.map_err(StoreError::from_worker)
    }

    /// Records cancellation without releasing possibly dispatched work reservations.
    /// A saved result remains immutable. No protocol response is sent by storage.
    ///
    /// # Errors
    /// Returns stale authority, missing interaction or storage failure.
    pub async fn cancel_mcp_work(
        &self,
        owner: &McpOwner,
        id: Digest,
        now_ms: i64,
    ) -> Result<McpStoredInteraction, StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = authority(&tx, &owner, now_ms)?;
            let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            if matches!(old.state, McpWorkState::Result | McpWorkState::Cancelled) { tx.commit()?; return Ok(old); }
            tx.execute("UPDATE mcp_interactions SET state='cancelled',revision=revision+1 WHERE interaction_id=?1", [id.to_string()])?;
            Event{interaction: Some(id),kind: "work_cancelled",now,payload: &Value::Bool(old.outstanding)}.append(&tx,&owner,&limits)?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            tx.commit()?; Ok(record)
        }).await.map_err(StoreError::from_worker)
    }

    /// Saves a protocol error for an already cancelled interaction without changing
    /// underlying work delivery, charges, or reservations. Deadlines do not prevent
    /// recording this terminal refusal; the owner and session must still be live.
    ///
    /// # Errors
    /// Returns stale authority, wrong state, conflicting reply or malformed error.
    pub async fn record_mcp_cancelled_reply(
        &self,
        owner: &McpOwner,
        id: Digest,
        reply: Vec<u8>,
        now_ms: i64,
    ) -> Result<McpStoredInteraction, StoreError> {
        timestamp(now_ms)?;
        if reply.len() > self.config.limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = authority(&tx, &owner, now_ms)?;
            let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            if old.state != McpWorkState::Cancelled { return Err(StoreError::Terminal); }
            session_authority(&tx, &owner, old.session, true)?;
            validate_reply(&old.request, &reply, &limits)?;
            validate_work_reply(&reply, McpWorkDelivery::Uncertain, &limits)?;
            let digest = hash_bytes(&reply);
            if let Some(previous) = old.reply_digest {
                if previous != digest { return Err(StoreError::IdempotencyConflict); }
                tx.commit()?; return Ok(old);
            }
            tx.execute("UPDATE mcp_interactions SET reply=?2,reply_digest=?3,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), reply, digest.to_string()])?;
            Event{interaction: Some(id),kind: "cancelled_reply_recorded",now,payload: &Value::Text(digest.to_string())}.append(&tx,&owner,&limits)?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            tx.commit()?; Ok(record)
        }).await.map_err(StoreError::from_worker)
    }

    /// Records attempted send or transport acceptance of an existing immutable
    /// reply. This does not authorize rerunning its handler or original operation.
    ///
    /// # Errors
    /// Returns stale authority/session, missing result, or storage failure.
    pub async fn record_mcp_delivery(
        &self,
        owner: &McpOwner,
        id: Digest,
        accepted: bool,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = authority(&tx, &owner, now_ms)?;
            let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            session_authority(&tx, &owner, old.session, true)?;
            if old.reply.is_none() || (accepted && old.send_attempts == 0) { return Err(StoreError::Invalid); }
            if accepted && old.transport_accepted { tx.commit()?; return Ok(()); }
            let attempts = old.send_attempts.checked_add(u64::from(!accepted)).filter(|v| *v <= i64::MAX as u64).ok_or(StoreError::Invalid)?;
            tx.execute("UPDATE mcp_interactions SET send_attempts=?2,transport_accepted=?3,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), attempts as i64, accepted || old.transport_accepted])?;
            Event{interaction: Some(id),kind: if accepted { "reply_transport_accepted" } else { "reply_send_attempted" },now,payload: &Value::Integer(attempts as i64)}.append(&tx,&owner,&limits)?;
            tx.commit()?; Ok(())
        }).await.map_err(StoreError::from_worker)
    }

    /// Reads protected historical evidence by exact owner and interaction identity.
    /// The calling service must authorize current access to the returned labels.
    /// Ownership expiry does not erase history or authorize new work.
    ///
    /// # Errors
    /// Returns missing/cross-owner identity, corrupt evidence, or storage failure.
    pub async fn mcp_interaction(
        &self,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<McpStoredInteraction, StoreError> {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| interaction(db, &owner, id, &limits)?.ok_or(StoreError::Missing))
            .await
            .map_err(StoreError::from_worker)
    }

    /// Reads cumulative host usage without changing authority or reservations.
    ///
    /// # Errors
    /// Returns missing owner, corrupt counters, or storage failure.
    pub async fn mcp_owner_usage(&self, owner: &McpOwner) -> Result<McpOwnerUsage, StoreError> {
        host_owner(owner)?;
        let owner = owner.clone();
        self.connection
            .call(move |db| -> Result<_, StoreError> { checked_usage(db, &owner) })
            .await
            .map_err(StoreError::from_worker)
    }

    /// Explicitly reconciles uncertain work against a retained known-completion or
    /// known-not-started receipt. Cancellation, saved RPC replies, and spent calls
    /// remain immutable. The caller must authenticate and authorize reconciliation.
    ///
    /// # Errors
    /// Returns stale ownership, missing/conflicting evidence, wrong state or storage failure.
    pub async fn settle_mcp_work(
        &self,
        owner: &McpOwner,
        id: Digest,
        late_digest: Digest,
        now_ms: i64,
    ) -> Result<McpStoredInteraction, StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = authority(&tx, &owner, now_ms)?;
            let old = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            if let Some(settlement) = old.settlement_digest {
                if settlement != late_digest { return Err(StoreError::IdempotencyConflict); }
                tx.commit()?; return Ok(old);
            }
            if !matches!(old.state, McpWorkState::Cancelled | McpWorkState::Result) || !old.outstanding { return Err(StoreError::Invalid); }
            checked_usage(&tx, &owner)?;
            let mut statement = tx.prepare("SELECT digest,reply,protection,raw_digest,work_delivery,usage FROM mcp_late_results WHERE interaction_id=?1 AND digest=?2")?;
            let mut rows = statement.query(params![id.to_string(), late_digest.to_string()])?;
            let row = rows.next()?.ok_or(StoreError::Missing)?;
            let evidence = late_reply(row, id, &old.request, &limits)?;
            if evidence.work_delivery == McpWorkDelivery::Uncertain { return Err(StoreError::Invalid); }
            let labels = old.labels.union(&evidence.labels, &limits).map_err(|_| StoreError::Invalid)?;
            let protection = cbor::encode(&labels.to_value(&limits).map_err(|_| StoreError::Invalid)?, &limits)?;
            if protection.len() > limits.max_document_bytes / 8 { return Err(StoreError::Invalid); }
            drop(rows); statement.finish();
            run::release(&tx, &owner, &old, now, &limits)?;
            tx.execute("UPDATE mcp_interactions SET outstanding=0,settlement_digest=?2,protection=?3,work_delivery=?4,revision=revision+1 WHERE interaction_id=?1", params![id.to_string(), late_digest.to_string(), protection, evidence.work_delivery.as_str()])?;
            if tx.execute("UPDATE mcp_owners SET outstanding=outstanding-1 WHERE owner_key=?1 AND outstanding>0", [owner.key().to_string()])? != 1 { return Err(StoreError::Corrupt); }
            Event{interaction: Some(id),kind: "uncertain_work_settled",now,payload: &Value::Text(late_digest.to_string())}.append(&tx,&owner,&limits)?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            tx.commit()?; Ok(record)
        }).await.map_err(StoreError::from_worker)
    }
}

fn checked_usage(db: &Db, owner: &McpOwner) -> Result<McpOwnerUsage, StoreError> {
    let key = owner.key().to_string();
    let totals = db
        .query_row(
            "SELECT calls_spent,outstanding FROM mcp_owners WHERE owner_key=?1",
            [&key],
            |row| {
                Ok(McpOwnerUsage {
                    calls_spent: row.get(0)?,
                    outstanding: row.get(1)?,
                })
            },
        )
        .optional()?
        .ok_or(StoreError::Missing)?;
    let actual: (u64, u64) = db.query_row("SELECT coalesce(sum(call_charged),0),coalesce(sum(outstanding),0) FROM mcp_interactions WHERE owner_key=?1", [&key], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if (totals.calls_spent, totals.outstanding) != actual {
        return Err(StoreError::Corrupt);
    }
    Ok(totals)
}
fn identity(domain: &str, mut values: Vec<Value>, limits: &Limits) -> Result<Digest, StoreError> {
    values.insert(0, Value::Text(format!("htlk.mcp-{domain}/1")));
    Ok(hash_bytes(&cbor::encode(&Value::Array(values), limits)?))
}
fn map(value: &Value) -> Result<&cbor::Map, StoreError> {
    if let Value::Map(map) = value {
        Ok(map)
    } else {
        Err(StoreError::Invalid)
    }
}
fn field<'a>(map: &'a cbor::Map, name: &str) -> Result<&'a Value, StoreError> {
    map.get(name).ok_or(StoreError::Invalid)
}
fn bounded_blob(
    row: &rusqlite::Row<'_>,
    index: usize,
    limits: &Limits,
) -> Result<Option<Vec<u8>>, StoreError> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        rusqlite::types::ValueRef::Blob(bytes) if bytes.len() <= limits.max_document_bytes / 8 => {
            Ok(Some(bytes.to_vec()))
        }
        _ => Err(StoreError::Corrupt),
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod audit_tests {
    use super::*;

    #[test]
    fn recovery_pages_admitted_history_larger_than_one_document_and_checks_orphans() {
        actix::System::new().block_on(async {
            let limits = Limits { max_document_bytes: 16 * 1024, ..Limits::default() };
            let config = StoreConfig { limits: limits.clone(), max_page_size: 2, ..StoreConfig::default() };
            let path = std::env::temp_dir().join(format!("htlk-client-history-{}-{}.sqlite", std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            let store = SqliteStore::open(&path, config.clone()).await.unwrap();
            let run_id = RunId::new("history".into(), &limits).unwrap();
            let root = ScopeInstanceId::root(&run_id, &limits).unwrap();
            store.create_run(RunSeed { run_id: run_id.clone(), fingerprint: hash_bytes(b"graph"), root_scope: root,
                actor: "alice".into(), causation: "test".into(), timestamp_ms: 1 }).await.unwrap();
            let lease = store.acquire(&run_id, "worker".into(), 1, 1000).await.unwrap();
            store.commit(&lease, Transition {
                context: TransitionContext { command_id: "scope".into(), actor: "worker".into(), causation: "test".into(), timestamp_ms: 2 },
                writes: vec![RecordWrite { key: RecordKey { family: RecordFamily::Scope, id: root.to_string() }, expected_revision: None, final_record: false,
                    payload: JsonDocument::new(br#"{"principal":"alice","deadline_ms":900}"#, &limits).unwrap().value().clone() }],
                next_status: None, root: None, expected_fingerprint: None,
            }).await.unwrap();
            let owner = McpOwner::new(HostContext::new("alice".into(), &limits).unwrap(), McpOwnerScope::Run(run_id.clone()), lease.fence(), &limits).unwrap();
            let session = store.open_mcp_epoch(&owner, hash_bytes(b"server"), 3).await.unwrap();
            let mut total = 0;
            for id in 0..20 {
                let request = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"roots/list","params":{{"padding":"{}"}}}}"#, "x".repeat(1024)).into_bytes();
                total += request.len();
                store.receive_run_mcp_interaction(&owner,None,McpInteractionIngress{session: session.id,request,labels: SecurityLabels::default(),deadline_ms: 800,now_ms: 4,maximum_records: 32}).await.unwrap();
            }
            assert!(total > limits.max_document_bytes);
            store.close().await.unwrap();
            let store = SqliteStore::open(&path, config).await.unwrap();
            store.validate_run_mcp_interactions(&run_id).await.unwrap();
            // An orphan reservation must still be detected after the last page.
            let run = run_id.clone();
            store.connection.call(move |db| -> Result<_, StoreError> {
                let payload = transitions::checkpoint_payload(db, &[0xa0])?;
                Ok(db.execute("INSERT INTO record_heads(run_id,family,record_id,revision,final,payload_digest) VALUES(?1,'reservation','client:orphan',1,0,?2)", params![run.as_str(), payload])?)
            }).await.unwrap();
            assert_eq!(store.validate_run_mcp_interactions(&run_id).await.unwrap_err(), StoreError::Corrupt);
            store.connection.call(|db| db.execute("DELETE FROM record_heads WHERE record_id='client:orphan'", [])).await.unwrap();
            // Corruption in a later page cannot be skipped by bounded iteration.
            store.connection.call(|db| db.execute("UPDATE mcp_interactions SET raw_digest=?1 WHERE interaction_id=(SELECT max(interaction_id) FROM mcp_interactions)", [hash_bytes(b"wrong").to_string()])).await.unwrap();
            assert_eq!(store.validate_run_mcp_interactions(&run_id).await.unwrap_err(), StoreError::Corrupt);
            store.close().await.unwrap();
            for suffix in ["", "-wal", "-shm"] { let _ = std::fs::remove_file(format!("{}{suffix}", path.display())); }
        });
    }
}
