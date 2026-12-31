//! Cross-check final producer and output records inside the accepting transaction.
use super::*;
use crate::identity::InvocationId;
use crate::store::db::Transaction;

pub(in crate::store) fn check_artifact_write(
    tx: &Transaction<'_>,
    run: &RunId,
    write: &RecordWrite,
    limits: &Limits,
) -> Result<(), StoreError> {
    if write.key.family != RecordFamily::Artifact {
        return Ok(());
    }
    if !write.final_record || write.expected_revision.is_some() {
        return Err(StoreError::Terminal);
    }
    let metadata =
        ArtifactMetadata::from_value(&write.payload, limits).map_err(StoreError::corrupt)?;
    if metadata.artifact_id().to_string() != write.key.id {
        return Err(StoreError::Corrupt);
    }

    #[cfg(feature = "postgres")]
    if projected_evidence(tx, run, &metadata, limits, false)? {
        return reserve(tx, run, &metadata);
    }
    check_evidence(tx, run, &metadata, limits)?;
    reserve(tx, run, &metadata)
}

// A missing or inconsistent row takes the ordinary path so the original
// validation order, tombstone handling and slot repair still apply. A database
// error always propagates and can never authorize a repair.
#[cfg(feature = "postgres")]
pub(super) fn projected_evidence(
    tx: &Transaction<'_>,
    run: &RunId,
    metadata: &ArtifactMetadata,
    limits: &Limits,
    recovery: bool,
) -> Result<bool, StoreError> {
    let Some(pg) = tx.postgres() else {
        return Ok(false);
    };
    let Some(evidence) = pg.artifact_evidence(run.as_str(), metadata, slot(metadata)?, recovery)?
    else {
        return Ok(false);
    };
    check_projection(run, metadata, limits, recovery, evidence)
}

#[cfg(feature = "postgres")]
pub(super) fn check_projection(
    run: &RunId,
    metadata: &ArtifactMetadata,
    limits: &Limits,
    recovery: bool,
    evidence: postgres::ArtifactEvidence,
) -> Result<bool, StoreError> {
    if recovery {
        metadata
            .verify_value(
                evidence.value.as_deref().ok_or(StoreError::Corrupt)?,
                limits,
            )
            .map_err(StoreError::corrupt)?;
    }
    match metadata.producer() {
        ArtifactProducer::RunInput { run_id, .. } => Ok(run_id == run),
        ArtifactProducer::NodeOutput { port, .. } => {
            let bytes = evidence.invocation.ok_or(StoreError::Corrupt)?;
            let Value::Map(invocation) =
                cbor::decode(&bytes, limits).map_err(StoreError::corrupt)?
            else {
                return Err(StoreError::Corrupt);
            };
            verify_output(&invocation, port.as_str(), metadata)?;
            Ok(true)
        },
    }
}

pub(super) fn check_evidence(
    tx: &Transaction<'_>,
    run: &RunId,
    metadata: &ArtifactMetadata,
    limits: &Limits,
) -> Result<(), StoreError> {
    check_staged(tx, metadata)?;
    check_producer(tx, run, metadata, limits)?;
    check_parents(tx, metadata)
}

fn check_staged(tx: &Transaction<'_>, metadata: &ArtifactMetadata) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM graphs WHERE fingerprint=?1)",
        [metadata.validation_profile().to_string()],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(StoreError::Missing);
    }
    let staged: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM value_blobs WHERE blob_digest=?1)",
        [metadata.storage_reference().to_string()],
        |r| r.get(0),
    )?;
    if !staged {
        return Err(StoreError::Missing);
    }
    Ok(())
}

fn check_producer(
    tx: &Transaction<'_>,
    run: &RunId,
    metadata: &ArtifactMetadata,
    limits: &Limits,
) -> Result<(), StoreError> {
    match metadata.producer() {
        ArtifactProducer::RunInput { run_id, .. } if run_id != run => {
            return Err(StoreError::Corrupt);
        },
        // ArtifactMetadata::from_value has already rejected run-input lineage.
        ArtifactProducer::RunInput { .. } => {},
        ArtifactProducer::NodeOutput { invocation_id, port } => {
            let invocation = load_invocation(tx, run, invocation_id, limits)?;
            verify_output(&invocation, port.as_str(), metadata)?;
        },
    }
    Ok(())
}

fn load_invocation(
    tx: &Transaction<'_>,
    run: &RunId,
    invocation_id: &InvocationId,
    limits: &Limits,
) -> Result<cbor::Map, StoreError> {
    let mut statement=tx.prepare("SELECT final,payload FROM records WHERE run_id=?1 AND family='invocation' AND record_id=?2")?;
    let mut rows = statement.query(params![run.as_str(), invocation_id.to_string()])?;
    let row = rows.next()?.ok_or(StoreError::Missing)?;
    if !row.get::<_, bool>(0)? {
        return Err(StoreError::Corrupt);
    }
    let bytes = row.get_ref(1)?.as_blob().map_err(StoreError::corrupt)?;
    let Value::Map(invocation) = cbor::decode(bytes, limits).map_err(StoreError::corrupt)? else {
        return Err(StoreError::Corrupt);
    };
    Ok(invocation)
}

pub(super) fn verify_output(
    invocation: &cbor::Map,
    port: &str,
    metadata: &ArtifactMetadata,
) -> Result<(), StoreError> {
    if invocation.get("status") != Some(&Value::Text("succeeded".into())) {
        return Err(StoreError::Corrupt);
    }
    let Some(Value::Map(outputs)) = invocation.get("outputs") else {
        return Err(StoreError::Corrupt);
    };
    let Some(Value::Map(output)) = outputs.get(port) else {
        return Err(StoreError::Corrupt);
    };
    if output.len() != 2
        || output.get("state") != Some(&Value::Text("value".into()))
        || output.get("artifact_id") != Some(&Value::Text(metadata.artifact_id().to_string()))
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

fn check_parents(tx: &Transaction<'_>, metadata: &ArtifactMetadata) -> Result<(), StoreError> {
    for parent in metadata.input_artifact_ids() {
        let accepted:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM records WHERE family='artifact' AND record_id=?1 AND final=1)",[parent.to_string()],|r|r.get(0))?;
        if !accepted {
            return Err(StoreError::Missing);
        }
    }
    Ok(())
}

pub(super) fn slot(
    metadata: &ArtifactMetadata,
) -> Result<(&'static str, String, i64, &str), StoreError> {
    let (kind, producer, extension, port) = match metadata.producer() {
        ArtifactProducer::RunInput {
            run_id,
            extension_number,
            port,
        } => (
            "run_input",
            run_id.to_string(),
            i64::try_from(*extension_number).map_err(StoreError::corrupt)?,
            port,
        ),
        ArtifactProducer::NodeOutput { invocation_id, port } => {
            ("node_output", invocation_id.to_string(), 0, port)
        },
    };
    Ok((kind, producer, extension, port.as_str()))
}

pub(super) fn verify_slot(
    tx: &Transaction<'_>,
    run: &RunId,
    metadata: &ArtifactMetadata,
) -> Result<(), StoreError> {
    let (kind, producer, extension, port) = slot(metadata)?;
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM artifact_producers WHERE producer_kind=?1 AND producer_id=?2 AND extension_number=?3 AND port=?4 AND artifact_id=?5 AND run_id=?6)",
        params![kind, producer, extension, port, metadata.artifact_id().to_string(), run.as_str()],
        |r| r.get(0),
    )?;
    valid.then_some(()).ok_or(StoreError::Corrupt)
}

pub(super) fn reserve(
    tx: &Transaction<'_>,
    run: &RunId,
    metadata: &ArtifactMetadata,
) -> Result<(), StoreError> {
    let (kind, producer, extension, port) = slot(metadata)?;
    let old=tx.query_row("SELECT artifact_id FROM artifact_producers WHERE producer_kind=?1 AND producer_id=?2 AND extension_number=?3 AND port=?4",params![kind,producer,extension,port],|r|r.get::<_,String>(0)).optional()?;
    if let Some(old) = old {
        return Err(if old == metadata.artifact_id().to_string() {
            StoreError::Terminal
        } else {
            StoreError::Corrupt
        });
    }
    tx.execute("INSERT INTO artifact_producers(producer_kind,producer_id,extension_number,port,artifact_id,run_id) VALUES(?1,?2,?3,?4,?5,?6)",params![kind,producer,extension,port,metadata.artifact_id().to_string(),run.as_str()])?;
    Ok(())
}

pub(in crate::store) fn check_output_publication(
    tx: &Transaction<'_>,
    run: &RunId,
    writes: &[RecordWrite],
    limits: &Limits,
) -> Result<(), StoreError> {
    for write in writes
        .iter()
        .filter(|w| w.key.family == RecordFamily::Invocation && w.final_record)
    {
        let Value::Map(invocation) = &write.payload else {
            continue;
        };
        if invocation.get("status") != Some(&Value::Text("succeeded".into())) {
            continue;
        }
        published_outputs(tx, run, &write.key.id, invocation, limits)?;
    }
    Ok(())
}

fn published_outputs(
    tx: &Transaction<'_>,
    run: &RunId,
    key: &str,
    invocation: &cbor::Map,
    limits: &Limits,
) -> Result<(), StoreError> {
    let invocation_id: InvocationId = key.parse().map_err(StoreError::corrupt)?;
    let Some(Value::Map(outputs)) = invocation.get("outputs") else {
        return Err(StoreError::Corrupt);
    };
    for (port, entry) in outputs.iter() {
        if let Some(id) = publication_id(entry)? {
            let metadata = published_metadata(tx, run, id, limits)?;
            if !matches!(metadata.producer(),ArtifactProducer::NodeOutput{invocation_id:owner,port:output} if *owner==invocation_id&&output.as_str()==port)
            {
                return Err(StoreError::Corrupt);
            }
            if metadata.artifact_id().to_string() != id {
                return Err(StoreError::Corrupt);
            }
        }
    }
    Ok(())
}

pub(super) fn publication_id(entry: &Value) -> Result<Option<&str>, StoreError> {
    let Value::Map(entry) = entry else {
        return Err(StoreError::Corrupt);
    };
    if entry.get("state") == Some(&Value::Text("absent".into())) && entry.len() == 1 {
        return Ok(None);
    }
    let Some(Value::Text(id)) = entry.get("artifact_id") else {
        return Err(StoreError::Corrupt);
    };
    if entry.len() != 2 || entry.get("state") != Some(&Value::Text("value".into())) {
        return Err(StoreError::Corrupt);
    }
    Ok(Some(id))
}

fn published_metadata(
    tx: &Transaction<'_>,
    run: &RunId,
    id: &str,
    limits: &Limits,
) -> Result<ArtifactMetadata, StoreError> {
    let (bytes, finalized): (Vec<u8>, bool) = tx.query_row(
        "SELECT payload,final FROM records WHERE run_id=?1 AND family='artifact' AND record_id=?2",
        params![run.as_str(), id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?.ok_or(StoreError::Missing)?;
    if !finalized {
        return Err(StoreError::Corrupt);
    }
    let value = cbor::decode(&bytes, limits).map_err(StoreError::corrupt)?;
    ArtifactMetadata::from_value(&value, limits).map_err(artifact_error)
}
