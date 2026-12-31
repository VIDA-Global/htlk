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

impl SqliteStore {
    pub(crate) async fn recover_artifacts(
        &self,
        lease: &RunLease,
        referenced: Vec<ArtifactId>,
        observed: i64,
        deadline: Option<std::time::Instant>,
        expected: BTreeMap<ArtifactId, Digest>,
    ) -> Result<(), StoreError> {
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
        self.check_artifacts(lease, referenced, observed, Slots::Verify, BTreeMap::new())
            .await
    }

    async fn check_artifacts(
        &self,
        lease: &RunLease,
        referenced: Vec<ArtifactId>,
        observed: i64,
        slots: Slots,
        expected: BTreeMap<ArtifactId, Digest>,
    ) -> Result<(), StoreError> {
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
        let check = move |db: &mut rusqlite::Connection| -> Result<(), StoreError> {
            let tx = match slots {
                Slots::Verify => db.transaction()?,
                Slots::Restore(_) => {
                    db.transaction_with_behavior(TransactionBehavior::Immediate)?
                },
            };
            check_slots(&tx, &lease, observed, referenced, &limits, slots, expected)?;
            tx.commit()?;
            Ok(())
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
fn check_slots(
    tx: &Transaction<'_>,
    lease: &RunLease,
    observed: i64,
    referenced: Vec<ArtifactId>,
    limits: &Limits,
    slots: Slots,
    mut expected: BTreeMap<ArtifactId, Digest>,
) -> Result<(), StoreError> {
    let header = load_header(tx, lease.run_id())?;
    check_authority(&header, lease, observed.max(header.last_time_ms))?;
    if header.status.is_terminal() {
        return Err(StoreError::Terminal);
    }
    let ids = recovery_ids(tx, lease.run_id(), referenced)?;
    let deadline = match slots {
        Slots::Verify => None,
        Slots::Restore(deadline) => deadline,
    };
    let ids: Vec<_> = ids.into_iter().collect();
    for page in ids.chunks(RECOVERY_PAGE) {
        transitions::check_processing(deadline)?;
        #[cfg(feature = "postgres")]
        if let Some(pg) = tx.postgres()
            && checked_page(pg, page, limits, deadline, &expected)?
        {
            for id in page {
                expected.remove(id);
            }
            continue;
        }
        for &id in page {
            transitions::check_processing(deadline)?;
            check_slot(tx, id, limits, slots, expected.remove(&id))?;
        }
    }
    if !expected.is_empty() {
        return Err(StoreError::Corrupt);
    }
    transitions::check_processing(deadline)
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
    expected: Option<Digest>,
) -> Result<(), StoreError> {
    let (run, value) = record(tx, id, limits, expected)?;
    let metadata = ArtifactMetadata::from_value(&value, limits).map_err(StoreError::corrupt)?;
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
    verify_blob(tx, &metadata, limits)?;
    publication::check_evidence(tx, &run, &metadata, limits)?;
    // Both artifact_id and the producer slot are unique. A matching row is
    // already canonical. Never turn a failed database read into a repair.
    match publication::verify_slot(tx, &run, &metadata) {
        Err(StoreError::Corrupt) if matches!(slots, Slots::Restore(_)) => {},
        result => return result,
    }
    tx.execute(
        "DELETE FROM artifact_producers WHERE artifact_id=?1",
        [id.to_string()],
    )?;
    publication::reserve(tx, &run, &metadata)
}

fn record(
    tx: &Transaction<'_>,
    id: ArtifactId,
    limits: &Limits,
    expected: Option<Digest>,
) -> Result<(RunId, Value), StoreError> {
    let (run, final_record, raw): (String, bool, Vec<u8>) = tx
        .query_row(
            "SELECT run_id,final,payload FROM records WHERE family='artifact' AND record_id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(StoreError::Corrupt)?;
    // A prior input check may cover the same immutable value only if the
    // complete canonical metadata still matches, including labels and profile.
    if !final_record
        || expected.is_some_and(|digest| htlk_executable::digest::hash_bytes(&raw) != digest)
    {
        return Err(StoreError::Corrupt);
    }
    let run = RunId::new(run, limits).map_err(StoreError::corrupt)?;
    let value = cbor::decode(&raw, limits).map_err(StoreError::corrupt)?;
    Ok((run, value))
}

fn verify_blob(
    tx: &Transaction<'_>,
    metadata: &ArtifactMetadata,
    limits: &Limits,
) -> Result<(), StoreError> {
    let bytes: Vec<u8> = tx
        .query_row(
            "SELECT value_bytes FROM value_blobs WHERE blob_digest=?1",
            [metadata.storage_reference().to_string()],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(StoreError::Corrupt)?;
    metadata
        .verify_value(&bytes, limits)
        .map_err(StoreError::corrupt)?;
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
        let Ok(run) = RunId::new(run, limits) else {
            return Ok(false);
        };
        let Ok(value) = cbor::decode(&raw, limits) else {
            return Ok(false);
        };
        let Ok(metadata) = ArtifactMetadata::from_value(&value, limits) else {
            return Ok(false);
        };
        if metadata.artifact_id() != id {
            return Ok(false);
        }
        let Ok(slot) = publication::slot(&metadata) else {
            return Ok(false);
        };
        dependencies.add(&run, &metadata, slot);
        accepted.push((run, metadata));
    }
    transitions::check_processing(deadline)?;
    let rows = pg.recovery_evidence(&dependencies)?;
    if rows.len() != ids.len() {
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
