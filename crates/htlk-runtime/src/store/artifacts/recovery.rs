//! Verify accepted bytes and rebuild producer slots under the lease.
use super::*;
use crate::store::db::Transaction;

impl SqliteStore {
    pub(crate) async fn recover_artifacts(
        &self,
        lease: &RunLease,
        referenced: Vec<ArtifactId>,
        observed: i64,
        deadline: Option<std::time::Instant>,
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
        self.connection
            .call(move |db| -> Result<(), StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let header = load_header(&tx, lease.run_id())?;
                check_authority(&header, &lease, observed.max(header.last_time_ms))?;
                if header.status.is_terminal() {
                    return Err(StoreError::Terminal);
                }

                let ids = recovery_ids(&tx, lease.run_id(), referenced)?;
                restore_slots(&tx, ids, &limits, deadline)?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }
}

// Producer-slot indexes are derived, never a substitute for canonical
// accepted metadata and the final producer/output crosslinks.
fn restore_slots(
    tx: &Transaction<'_>,
    ids: std::collections::BTreeSet<ArtifactId>,
    limits: &Limits,
    deadline: Option<std::time::Instant>,
) -> Result<(), StoreError> {
    for id in ids {
        transitions::check_processing(deadline)?;
        restore(tx, id, limits)?;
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

fn restore(tx: &Transaction<'_>, id: ArtifactId, limits: &Limits) -> Result<(), StoreError> {
    let (run, value) = record(tx, id, limits)?;
    let metadata = ArtifactMetadata::from_value(&value, limits).map_err(StoreError::corrupt)?;
    if metadata.artifact_id() != id {
        return Err(StoreError::Corrupt);
    }
    if retention::expired(tx, id, limits)?.is_some() {
        return Err(StoreError::Expired);
    }
    verify_blob(tx, &metadata, limits)?;
    tx.execute(
        "DELETE FROM artifact_producers WHERE artifact_id=?1",
        [id.to_string()],
    )?;
    check_artifact_write(
        tx,
        &run,
        &RecordWrite {
            key: RecordKey {
                family: RecordFamily::Artifact,
                id: id.to_string(),
            },
            expected_revision: None,
            final_record: true,
            payload: value,
        },
        limits,
    )?;
    Ok(())
}

fn record(
    tx: &Transaction<'_>,
    id: ArtifactId,
    limits: &Limits,
) -> Result<(RunId, Value), StoreError> {
    let (run, final_record, raw): (String, bool, Vec<u8>) = tx
        .query_row(
            "SELECT run_id,final,payload FROM records WHERE family='artifact' AND record_id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(StoreError::Corrupt)?;
    if !final_record {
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
