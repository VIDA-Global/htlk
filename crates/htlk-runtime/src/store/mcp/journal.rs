//! Append owner-scoped events and bound pages before decoding payloads.
use super::*;
impl SqliteStore {
    /// Reads a bounded owner journal page. This performs no dispatch or recovery.
    ///
    /// # Errors
    /// Returns invalid paging bounds, corrupt data or storage failure.
    pub async fn mcp_journal(
        &self,
        owner: &McpOwner,
        after: i64,
        page_size: usize,
    ) -> Result<Vec<McpJournalFact>, StoreError> {
        let count = self.page_size(page_size)?;
        if after < 0 {
            return Err(StoreError::Invalid);
        }
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| -> Result<_, StoreError> { page(db, &owner, after, count, &limits) })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn page(
    db: &Db,
    owner: &McpOwner,
    after: i64,
    count: i64,
    limits: &Limits,
) -> Result<Vec<McpJournalFact>, StoreError> {
    let mut statement = db.prepare("SELECT sequence,kind,generation,timestamp_ms,payload,interaction_id FROM mcp_events WHERE owner_key=?1 AND sequence>?2 ORDER BY sequence LIMIT ?3")?;
    let mut rows = statement.query(params![owner.key().to_string(), after, count])?;
    let mut result = Vec::new();
    let mut retained = 0usize;
    while let Some(row) = rows.next()? {
        let Some(entry) = bounded_entry(row, &mut retained, limits)? else {
            if result.is_empty() {
                return Err(StoreError::Invalid);
            }
            break;
        };
        result.push(entry);
    }
    Ok(result)
}
fn bounded_entry(
    row: &rusqlite::Row<'_>,
    retained: &mut usize,
    limits: &Limits,
) -> Result<Option<McpJournalFact>, StoreError> {
    let bytes = row.get_ref(4)?.as_blob().map_err(|_| StoreError::Corrupt)?;
    let kind: String = row.get(1)?;
    *retained = charged(*retained, bytes, &kind)?;
    if *retained > limits.max_document_bytes {
        return Ok(None);
    }
    decode(row, kind, bytes, limits).map(Some)
}
fn charged(retained: usize, bytes: &[u8], kind: &str) -> Result<usize, StoreError> {
    retained
        .checked_add(bytes.len())
        .and_then(|n| n.checked_add(kind.len() + 128))
        .ok_or(StoreError::Invalid)
}
fn decode(
    row: &rusqlite::Row<'_>,
    kind: String,
    bytes: &[u8],
    limits: &Limits,
) -> Result<McpJournalFact, StoreError> {
    Ok(McpJournalFact {
        interaction_id: row
            .get::<_, Option<String>>(5)?
            .map(|id| id.parse().map_err(|_| StoreError::Corrupt))
            .transpose()?,
        sequence: row.get(0)?,
        kind,
        generation: row.get(2)?,
        timestamp_ms: row.get(3)?,
        payload: cbor::decode(bytes, limits)?,
    })
}
pub(super) struct Event<'a> {
    pub interaction: Option<Digest>,
    pub kind: &'a str,
    pub now: i64,
    pub payload: &'a Value,
}
impl Event<'_> {
    pub(super) fn append(
        self,
        db: &Db,
        owner: &McpOwner,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Self {
            interaction,
            kind,
            now,
            payload,
        } = self;
        let payload = cbor::encode(payload, limits)?;
        db.execute("INSERT INTO mcp_events(owner_key,interaction_id,kind,generation,timestamp_ms,payload) VALUES(?1,?2,?3,?4,?5,?6)",
        params![owner.key().to_string(), interaction.map(|id| id.to_string()), kind, owner.generation(), now, payload])?;
        Ok(())
    }
}
