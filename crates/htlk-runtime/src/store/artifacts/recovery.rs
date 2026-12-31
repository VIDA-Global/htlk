//! Verify accepted bytes and rebuild producer slots under the lease.
use super::*;
use crate::store::db::Transaction;
use std::collections::BTreeMap;

pub(in crate::store) const RECOVERY_PAGE: usize = 16;

#[derive(Clone, Copy)]
enum Slots {
    Verify,
    Restore(Option<std::time::Instant>),
}

// A coordinator may retain proof of typed decoding across replies on one
// lease. The metadata digest covers the type, value digest, storage address,
// labels and provenance. Blobs are read and hashed again on every hit.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct RecoveryChecks {
    pub(crate) required: BTreeMap<ArtifactId, Digest>,
    pub(crate) capacity: usize,
    verified: BTreeMap<Digest, std::sync::Arc<ArtifactMetadata>>,
    retained_bytes: usize,
    bounds: Option<(usize, usize)>,
}

impl RecoveryChecks {
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn verified_count(&self) -> usize {
        self.verified.len()
    }

    fn bind(&mut self, limits: &Limits) {
        let bounds = (limits.max_document_bytes, limits.max_depth);
        if self.bounds != Some(bounds) || self.verified.len() > self.capacity {
            self.verified.clear();
            self.retained_bytes = 0;
            self.bounds = Some(bounds);
        }
    }
}

impl SqliteStore {
    pub(crate) async fn recover_artifacts(
        &self,
        lease: &RunLease,
        referenced: Vec<ArtifactId>,
        observed: i64,
        deadline: Option<std::time::Instant>,
        expected: RecoveryChecks,
    ) -> Result<RecoveryChecks, StoreError> {
        self.check_artifacts(
            lease,
            referenced,
            observed,
            Slots::Restore(deadline),
            expected,
        )
        .await
    }

    pub(crate) async fn verify_artifacts(
        &self,
        lease: &RunLease,
        referenced: Vec<ArtifactId>,
        observed: i64,
    ) -> Result<(), StoreError> {
        self.check_artifacts(
            lease,
            referenced,
            observed,
            Slots::Verify,
            RecoveryChecks::default(),
        )
        .await
        .map(drop)
    }

    async fn check_artifacts(
        &self,
        lease: &RunLease,
        referenced: Vec<ArtifactId>,
        observed: i64,
        slots: Slots,
        mut expected: RecoveryChecks,
    ) -> Result<RecoveryChecks, StoreError> {
        let limits = self.config.limits.clone();
        cbor::encode(
            &Value::Array(
                referenced
                    .iter()
                    .map(|id| Value::Text(id.to_string()))
                    .collect(),
            ),
            &limits,
        )?;
        let lease = lease.clone();
        let check = move |db: &mut rusqlite::Connection| -> Result<RecoveryChecks, StoreError> {
            let tx = slot_transaction(db, slots)?;
            expected.bind(&limits);
            check_authority_for_recovery(&tx, &lease, observed)?;
            check_slots(&tx, &lease, referenced, &limits, slots, &mut expected)?;
            tx.commit()?;
            Ok(expected)
        };
        match slots {
            Slots::Verify => self.connection.read(check).await,
            Slots::Restore(_) => self.connection.call(check).await,
        }
        .map_err(StoreError::from_worker)
    }
}

// Producer-slot indexes are derived, never a substitute for canonical
// accepted metadata and the final producer/output crosslinks.
fn check_authority_for_recovery(
    tx: &Transaction<'_>,
    lease: &RunLease,
    observed: i64,
) -> Result<(), StoreError> {
    let header = load_header(tx, lease.run_id())?;
    check_authority(&header, lease, observed.max(header.last_time_ms))?;
    if header.status.is_terminal() {
        return Err(StoreError::Terminal);
    }
    Ok(())
}

fn check_slots(
    tx: &Transaction<'_>,
    lease: &RunLease,

    referenced: Vec<ArtifactId>,
    limits: &Limits,
    slots: Slots,
    expected: &mut RecoveryChecks,
) -> Result<(), StoreError> {
    let ids = recovery_ids(tx, lease.run_id(), referenced)?;
    let deadline = match slots {
        Slots::Verify => None,
        Slots::Restore(deadline) => deadline,
    };
    let ids: Vec<_> = ids.into_iter().collect();
    for page in ids.chunks(RECOVERY_PAGE) {
        check_slot_page(tx, page, limits, slots, expected, deadline)?;
    }
    if !expected.required.is_empty() {
        return Err(StoreError::Corrupt);
    }
    transitions::check_processing(deadline)
}

fn check_slot_page(
    tx: &Transaction<'_>,
    page: &[ArtifactId],
    limits: &Limits,
    slots: Slots,
    expected: &mut RecoveryChecks,
    deadline: Option<std::time::Instant>,
) -> Result<(), StoreError> {
    transitions::check_processing(deadline)?;
    #[cfg(feature = "postgres")]
    if let Some(pg) = tx.postgres()
        && checked_page(pg, page, limits, deadline, &expected.required)?
    {
        for id in page {
            expected.required.remove(id);
        }
        return Ok(());
    }
    for &id in page {
        transitions::check_processing(deadline)?;
        check_slot(tx, id, limits, slots, expected)?;
    }
    Ok(())
}

fn recovery_ids(
    tx: &Transaction<'_>,
    run: &RunId,
    referenced: Vec<ArtifactId>,
) -> Result<std::collections::BTreeSet<ArtifactId>, StoreError> {
    let mut ids = std::collections::BTreeSet::from_iter(referenced);
    {
        let mut statement =
            tx.prepare("SELECT record_id FROM records WHERE run_id=?1 AND family='artifact'")?;
        let mut rows = statement.query([run.as_str()])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            ids.insert(id.parse().map_err(StoreError::corrupt)?);
        }
    }
    Ok(ids)
}

fn check_slot(
    tx: &Transaction<'_>,
    id: ArtifactId,
    limits: &Limits,
    slots: Slots,
    checks: &mut RecoveryChecks,
) -> Result<(), StoreError> {
    let (run, metadata, key) = record(tx, id, limits, checks)?;
    if metadata.artifact_id() != id {
        return Err(StoreError::Corrupt);
    }
    #[cfg(feature = "postgres")]
    if publication::projected_evidence(tx, &run, &metadata, limits, true)? {
        return Ok(());
    }
    if retention::expired(tx, id, limits)?.is_some() {
        return Err(StoreError::Expired);
    }
    verify_blob(tx, &metadata, limits, key, checks)?;
    publication::check_evidence(tx, &run, &metadata, limits)?;
    verify_or_restore(tx, &run, &metadata, slots)
}

fn verify_or_restore(
    tx: &Transaction<'_>,
    run: &RunId,
    metadata: &ArtifactMetadata,
    slots: Slots,
) -> Result<(), StoreError> {
    let id = metadata.artifact_id(); // Both artifact_id and the producer slot are unique. A matching row is
    // already canonical. Never turn a failed database read into a repair.
    match publication::verify_slot(tx, run, metadata) {
        Err(StoreError::Corrupt) if matches!(slots, Slots::Restore(_)) => {},
        result => return result,
    }
    tx.execute(
        "DELETE FROM artifact_producers WHERE artifact_id=?1",
        [id.to_string()],
    )?;
    publication::reserve(tx, run, metadata)
}

type CheckedRecord = (
    RunId,
    std::sync::Arc<ArtifactMetadata>,
    Option<(Digest, usize)>,
);

fn record(
    tx: &Transaction<'_>,
    id: ArtifactId,
    limits: &Limits,
    checks: &mut RecoveryChecks,
) -> Result<CheckedRecord, StoreError> {
    let (run, final_record, raw): (String, bool, Vec<u8>) = tx
        .query_row(
            "SELECT run_id,final,payload FROM records WHERE family='artifact' AND record_id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(StoreError::Corrupt)?;
    decode_record(run, final_record, raw, id, limits, checks)
}

fn decode_record(
    run: String,
    final_record: bool,
    raw: Vec<u8>,
    id: ArtifactId,
    limits: &Limits,
    checks: &mut RecoveryChecks,
) -> Result<CheckedRecord, StoreError> {
    // A prior input check may cover the same immutable value only if the
    // complete canonical metadata still matches, including labels and profile.
    let expected = checks.required.remove(&id);
    let key = (checks.capacity > 0 || expected.is_some())
        .then(|| htlk_executable::digest::hash_bytes(&raw));
    if !final_record || (expected.is_some() && expected != key) {
        return Err(StoreError::Corrupt);
    }
    let run = RunId::new(run, limits).map_err(StoreError::corrupt)?;
    // Only the immutable decoded representation can be shared. Matching
    // metadata does not establish the current run, lease or producer slot.
    if let Some(hash) = key
        && let Some(metadata) = checks.verified.get(&hash)
    {
        return Ok((run, metadata.clone(), Some((hash, raw.len()))));
    }
    let value = cbor::decode(&raw, limits).map_err(StoreError::corrupt)?;
    let metadata = ArtifactMetadata::from_value(&value, limits).map_err(StoreError::corrupt)?;
    Ok((
        run,
        std::sync::Arc::new(metadata),
        key.map(|k| (k, raw.len())),
    ))
}

fn verify_blob(
    tx: &Transaction<'_>,
    metadata: &std::sync::Arc<ArtifactMetadata>,
    limits: &Limits,
    key: Option<(Digest, usize)>,
    checks: &mut RecoveryChecks,
) -> Result<(), StoreError> {
    let bytes: Vec<u8> = tx
        .query_row(
            "SELECT value_bytes FROM value_blobs WHERE blob_digest=?1",
            [metadata.storage_reference().to_string()],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(StoreError::Corrupt)?;
    if key.is_some_and(|(hash, _)| checks.verified.contains_key(&hash)) {
        if htlk_executable::digest::hash_bytes(&bytes) != metadata.storage_reference() {
            return Err(StoreError::Corrupt);
        }
        return Ok(());
    }
    metadata
        .verify_value(&bytes, limits)
        .map_err(StoreError::corrupt)?;
    // Bound both entry count and encoded metadata. Never retain blob bytes.
    if let Some((hash, size)) = key
        && checks.verified.len() < checks.capacity
        && checks.retained_bytes.saturating_add(size) <= limits.max_document_bytes.min(1 << 20)
    {
        checks.retained_bytes += size;
        checks.verified.insert(hash, metadata.clone());
    }
    Ok(())
}

#[cfg(feature = "postgres")]
fn checked_page(
    pg: &postgres::Database,
    ids: &[ArtifactId],
    limits: &Limits,
    deadline: Option<std::time::Instant>,
    expected: &BTreeMap<ArtifactId, Digest>,
) -> Result<bool, StoreError> {
    let rows = pg.recovery_records(ids)?;
    if rows.len() != ids.len() {
        return Ok(false);
    }
    let mut dependencies = postgres::recovery::Dependencies::default();
    let mut accepted = Vec::with_capacity(ids.len());
    for (&id, (run, raw)) in ids.iter().zip(rows) {
        transitions::check_processing(deadline)?;
        if expected
            .get(&id)
            .is_some_and(|digest| &htlk_executable::digest::hash_bytes(&raw) != digest)
        {
            return Ok(false);
        }
        let Some((run, metadata)) = parse_projection(run, &raw, id, limits) else {
            return Ok(false);
        };
        let Ok(slot) = publication::slot(&metadata) else {
            return Ok(false);
        };
        dependencies.add(&run, &metadata, slot);
        accepted.push((run, metadata));
    }
    verify_evidence(pg, &dependencies, accepted, limits, deadline)
}

#[cfg(feature = "postgres")]
fn verify_evidence(
    pg: &postgres::Database,
    dependencies: &postgres::recovery::Dependencies,
    accepted: Vec<(RunId, ArtifactMetadata)>,
    limits: &Limits,
    deadline: Option<std::time::Instant>,
) -> Result<bool, StoreError> {
    transitions::check_processing(deadline)?;
    let rows = pg.recovery_evidence(dependencies)?;
    if rows.len() != accepted.len() {
        return Ok(false);
    }
    for ((run, metadata), evidence) in accepted.into_iter().zip(rows) {
        transitions::check_processing(deadline)?;
        if !matches!(
            publication::check_projection(&run, &metadata, limits, true, evidence),
            Ok(true)
        ) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(feature = "postgres")]
fn parse_projection(
    run: String,
    raw: &[u8],
    id: ArtifactId,
    limits: &Limits,
) -> Option<(RunId, ArtifactMetadata)> {
    let run = RunId::new(run, limits).ok()?;
    let value = cbor::decode(raw, limits).ok()?;
    let metadata = ArtifactMetadata::from_value(&value, limits).ok()?;
    (metadata.artifact_id() == id).then_some((run, metadata))
}

fn slot_transaction(
    db: &mut rusqlite::Connection,
    slots: Slots,
) -> Result<Transaction<'_>, StoreError> {
    Ok(match slots {
        Slots::Verify => db.transaction()?,
        Slots::Restore(_) => db.transaction_with_behavior(TransactionBehavior::Immediate)?,
    })
}
