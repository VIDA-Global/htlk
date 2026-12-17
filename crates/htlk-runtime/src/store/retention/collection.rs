//! Reclaim only unprotected blobs from a bounded digest page.
use super::*;
use std::collections::BTreeSet;
impl SqliteStore {
    pub(crate) async fn collect_garbage(
        &self,
        after: Option<Digest>,
        page_size: usize,
    ) -> Result<GarbageCollection, StoreError> {
        if page_size == 0 || page_size > self.config.max_page_size {
            return Err(StoreError::Invalid);
        }
        let limits = self.config.limits.clone();
        let after = after.map(|d| d.to_string());
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let active: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM runs WHERE status='running')",
                    [],
                    |r| r.get(0),
                )?;
                let candidates = page(&tx, after, page_size)?;
                let scanned = candidates.len();
                let next = if scanned == page_size {
                    candidates.last().copied()
                } else {
                    None
                };
                let (found, retained) = references(&tx, &candidates, &limits)?;
                let removed = remove(&tx, candidates, active, &found, &retained)?;
                tx.commit()?;
                Ok(GarbageCollection {
                    scanned,
                    removed,
                    next,
                })
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
type Blobs = BTreeSet<Digest>;
fn page(
    tx: &rusqlite::Transaction<'_>,
    after: Option<String>,
    page_size: usize,
) -> Result<Blobs, StoreError> {
    let mut candidates = Blobs::new();
    let mut statement=tx.prepare("SELECT blob_digest FROM value_blobs WHERE (?1 IS NULL OR blob_digest>?1) ORDER BY blob_digest LIMIT ?2")?;
    let mut rows = statement.query(params![after, page_size as i64])?;
    while let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        let id: Digest = value.parse().map_err(StoreError::corrupt)?;
        candidates.insert(id);
    }
    Ok(candidates)
}
fn references(
    tx: &rusqlite::Transaction<'_>,
    candidates: &Blobs,
    limits: &Limits,
) -> Result<(Blobs, Blobs), StoreError> {
    let mut found = Blobs::new();
    let mut retained = Blobs::new();
    let mut statement =
        tx.prepare("SELECT payload,payload_digest FROM records WHERE family='artifact'")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let value = checkpoint(row, 0, limits)?;
        let metadata = ArtifactMetadata::from_value(&value, limits).map_err(StoreError::corrupt)?;
        let blob = metadata.storage_reference();
        if candidates.contains(&blob) {
            found.insert(blob);
            if expired(tx, metadata.artifact_id(), limits)?.is_none() {
                retained.insert(blob);
            }
        }
    }
    Ok((found, retained))
}
fn remove(
    tx: &rusqlite::Transaction<'_>,
    candidates: Blobs,
    active: bool,
    found: &Blobs,
    retained: &Blobs,
) -> Result<usize, StoreError> {
    let mut removed = 0;
    for digest in candidates {
        if retained.contains(&digest) || (active && !found.contains(&digest)) {
            continue;
        }
        removed += tx.execute(
            "DELETE FROM value_blobs WHERE blob_digest=?1",
            [digest.to_string()],
        )?;
    }
    Ok(removed)
}
