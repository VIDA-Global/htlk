//! Retain late evidence without changing authoritative results or accounting.
use super::*;
/// Unselected evidence, including the actual delivery classification and usage.
pub struct McpLateEvidence {
    /// Original response bytes.
    pub reply: Vec<u8>,
    /// Additional protections.
    pub labels: SecurityLabels,
    /// Actual work delivery, independent of response transmission.
    pub work_delivery: McpWorkDelivery,
    /// Provider usage when available.
    pub usage: Option<Value>,
}
impl SqliteStore {
    /// Preserves a late reply even after expiry/fencing. The exact known interaction
    /// and request ID are checked, labels are unioned, and no authoritative result,
    /// receipt, or work accounting changes. Retention is explicitly bounded.
    ///
    /// # Errors
    /// Returns missing identity, malformed reply, exhausted retention or storage failure.
    pub async fn retain_mcp_late_reply(
        &self,
        owner: &McpOwner,
        id: Digest,
        evidence: McpLateEvidence,
        maximum_replies: usize,
    ) -> Result<Digest, StoreError> {
        let McpLateEvidence {
            reply,
            labels,
            work_delivery,
            usage,
        } = evidence;
        self.check_evidence_bounds(reply.len(), maximum_replies)?;
        let usage = encode_usage(usage, &self.config.limits)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let old = evidence_target(&tx,&owner,id,&reply,&limits)?;
            let raw_digest = hash_bytes(&reply);
            let digest = late_identity(id, raw_digest, work_delivery, usage.as_deref(), &limits)?;
            let protection=old.labels.union(&labels,&limits).map_err(|_|StoreError::Invalid)?;
            let protection=merge_protection(&tx,id,digest,protection,maximum_replies,&limits)?;
            tx.execute("INSERT INTO mcp_late_results VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(interaction_id,digest) DO UPDATE SET protection=excluded.protection",
                params![id.to_string(), digest.to_string(), reply, protection, raw_digest.to_string(), work_delivery.as_str(), usage])?;
            tx.commit()?; Ok(digest)
        }).await.map_err(StoreError::from_worker)
    }

    fn check_evidence_bounds(&self, size: usize, maximum_replies: usize) -> Result<(), StoreError> {
        if size > self.config.limits.max_document_bytes / 8
            || maximum_replies == 0
            || maximum_replies > self.config.max_page_size
        {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }
    /// Reads a bounded late-evidence page by digest, without adopting it as a result.
    ///
    /// # Errors
    /// Returns missing owner/interaction, invalid bounds, corruption or storage failure.
    pub async fn mcp_late_replies(
        &self,
        owner: &McpOwner,
        id: Digest,
        after: Option<Digest>,
        page_size: usize,
    ) -> Result<Vec<McpLateReply>, StoreError> {
        let count = self.page_size(page_size)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let old = interaction(db, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
                page(db, &old, after, count, &limits)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn page(
    db: &Db,
    old: &McpStoredInteraction,
    after: Option<Digest>,
    count: i64,
    limits: &Limits,
) -> Result<Vec<McpLateReply>, StoreError> {
    let id = old.id;
    let mut statement = db.prepare("SELECT digest,reply,protection,raw_digest,work_delivery,usage FROM mcp_late_results WHERE interaction_id=?1 AND digest>?2 ORDER BY digest LIMIT ?3")?;
    let mut rows = statement.query(params![
        id.to_string(),
        after.map_or_else(String::new, |id| id.to_string()),
        count
    ])?;
    let mut replies = Vec::new();
    let mut retained = 0usize;
    while let Some(row) = rows.next()? {
        let result = late_reply(row, id, &old.request, limits)?;
        retained = retained_size(retained, &result, limits)?;
        if retained > limits.max_document_bytes {
            break;
        }
        replies.push(result);
    }
    Ok(replies)
}
fn evidence_target(
    tx: &Db,
    owner: &McpOwner,
    id: Digest,
    reply: &[u8],
    limits: &Limits,
) -> Result<McpStoredInteraction, StoreError> {
    let old = interaction(tx, owner, id, limits)?.ok_or(StoreError::Missing)?;
    validate_reply(&old.request, reply, limits)?;
    Ok(old)
}
fn retained_size(
    retained: usize,
    result: &McpLateReply,
    limits: &Limits,
) -> Result<usize, StoreError> {
    let size = result.reply.len()
        + cbor::encode(
            &result
                .labels
                .to_value(limits)
                .map_err(|_| StoreError::Corrupt)?,
            limits,
        )?
        .len()
        + result
            .usage
            .as_ref()
            .map(|value| cbor::encode(value, limits))
            .transpose()?
            .map_or(0, |bytes| bytes.len())
        + 512;
    retained.checked_add(size).ok_or(StoreError::Invalid)
}
fn merge_protection(
    tx: &Db,
    id: Digest,
    digest: Digest,
    mut protection: SecurityLabels,
    maximum_replies: usize,
    limits: &Limits,
) -> Result<Vec<u8>, StoreError> {
    let existing: Option<Vec<u8>> = tx
        .query_row(
            "SELECT protection FROM mcp_late_results WHERE interaction_id=?1 AND digest=?2",
            params![id.to_string(), digest.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        let previous = SecurityLabels::from_value(&cbor::decode(&existing, limits)?, limits)
            .map_err(|_| StoreError::Corrupt)?;
        protection = protection
            .union(&previous, limits)
            .map_err(|_| StoreError::Invalid)?;
    } else {
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM mcp_late_results WHERE interaction_id=?1",
            [id.to_string()],
            |row| row.get(0),
        )?;
        if count >= maximum_replies as i64 {
            return Err(StoreError::Invalid);
        }
    }
    encode_protection(&protection, limits)
}
fn late_identity(
    id: Digest,
    raw: Digest,
    delivery: McpWorkDelivery,
    usage: Option<&[u8]>,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    identity(
        "late",
        vec![
            Value::Text(id.to_string()),
            Value::Text(raw.to_string()),
            Value::Text(delivery.as_str().into()),
            usage.map_or(Value::Null, |bytes| {
                Value::Text(hash_bytes(bytes).to_string())
            }),
        ],
        limits,
    )
}
pub(in crate::store::mcp) fn late_reply(
    row: &rusqlite::Row<'_>,
    id: Digest,
    request: &[u8],
    limits: &Limits,
) -> Result<McpLateReply, StoreError> {
    let reply = bounded_blob(row, 1, limits)?.ok_or(StoreError::Corrupt)?;
    let protection = bounded_blob(row, 2, limits)?.ok_or(StoreError::Corrupt)?;
    let usage = bounded_blob(row, 5, limits)?;
    let identity = verify(row, id, &reply, usage.as_deref(), limits)?;
    assemble(request, reply, protection, usage, identity, limits)
}
fn assemble(
    request: &[u8],
    reply: Vec<u8>,
    protection: Vec<u8>,
    usage: Option<Vec<u8>>,
    identity: EvidenceId,
    limits: &Limits,
) -> Result<McpLateReply, StoreError> {
    let EvidenceId {
        raw_digest,
        work_delivery,
        digest,
    } = identity;
    validate_reply(request, &reply, limits).map_err(|_| StoreError::Corrupt)?;
    let labels = SecurityLabels::from_value(&cbor::decode(&protection, limits)?, limits)
        .map_err(|_| StoreError::Corrupt)?;
    Ok(McpLateReply {
        digest,
        raw_digest,
        work_delivery,
        reply,
        labels,
        usage: usage
            .map(|bytes| cbor::decode(&bytes, limits))
            .transpose()?,
    })
}
struct EvidenceId {
    raw_digest: Digest,
    work_delivery: McpWorkDelivery,
    digest: Digest,
}
fn read_identity(row: &rusqlite::Row<'_>) -> Result<EvidenceId, StoreError> {
    let raw_digest = row
        .get::<_, String>(3)?
        .parse()
        .map_err(|_| StoreError::Corrupt)?;
    let work_delivery =
        McpWorkDelivery::parse(&row.get::<_, String>(4)?).ok_or(StoreError::Corrupt)?;
    let digest = row
        .get::<_, String>(0)?
        .parse()
        .map_err(|_| StoreError::Corrupt)?;
    Ok(EvidenceId {
        raw_digest,
        work_delivery,
        digest,
    })
}
fn verify(
    row: &rusqlite::Row<'_>,
    id: Digest,
    reply: &[u8],
    usage: Option<&[u8]>,
    limits: &Limits,
) -> Result<EvidenceId, StoreError> {
    let identity = read_identity(row)?;
    let EvidenceId {
        raw_digest,
        work_delivery,
        digest,
    } = identity;
    if hash_bytes(reply) != raw_digest
        || late_identity(id, raw_digest, work_delivery, usage, limits)? != digest
    {
        return Err(StoreError::Corrupt);
    }
    Ok(identity)
}
