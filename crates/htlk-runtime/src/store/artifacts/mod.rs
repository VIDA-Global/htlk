//! Value bytes may be staged first; only journaled final metadata accepts a value.
use super::*;
use crate::artifact::{ArtifactError, ArtifactMetadata, ArtifactProducer, PreparedArtifact};
use crate::identity::ArtifactId;

mod publication;
mod recovery;
pub(super) use publication::{check_artifact_write, check_output_publication};
impl SqliteStore {
    /// Stages a type-checked proposal's immutable canonical bytes under their raw
    /// content address. This publishes no artifact or successful outcome. Unused
    /// staged data can be collected after retention/reference checks.
    ///
    /// # Errors
    /// Returns representation or integrity mismatch and database failures.
    pub async fn stage_artifact(&self, artifact: &PreparedArtifact) -> Result<Digest, StoreError> {
        if artifact.bytes().len() > self.config.limits.max_document_bytes {
            return Err(StoreError::Invalid);
        }
        artifact
            .metadata()
            .verify_value(artifact.bytes(), &self.config.limits)
            .map_err(artifact_error)?;
        let reference = artifact.metadata().storage_reference();
        let bytes = artifact.bytes().to_vec();
        self.connection
            .call(move |db| -> Result<Digest, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                stage_bytes(&tx, reference, &bytes)?;
                tx.commit()?;
                Ok(reference)
            })
            .await
            .map_err(StoreError::from_worker)
    }
    pub(crate) async fn artifact_metadata(
        &self,
        id: ArtifactId,
    ) -> Result<ArtifactMetadata, StoreError> {
        let limits = self.config.limits.clone();
        self.connection
            .call(move |db| -> Result<ArtifactMetadata, StoreError> {
                let mut statement = db.prepare(
                    "SELECT payload,final FROM records WHERE family='artifact' AND record_id=?1",
                )?;
                let mut rows = statement.query([id.to_string()])?;
                let row = rows.next()?.ok_or(StoreError::Missing)?;
                if !row.get::<_, bool>(1)? {
                    return Err(StoreError::Corrupt);
                }
                let bytes = row.get_ref(0)?.as_blob().map_err(|_| StoreError::Corrupt)?;
                decode_metadata(bytes, id, &limits)
            })
            .await
            .map_err(StoreError::from_worker)
    }
    pub(crate) async fn artifact_bytes(
        &self,
        id: ArtifactId,
        reference: Digest,
    ) -> Result<Vec<u8>, StoreError> {
        self.artifact_bytes_limited(id, reference, self.config.limits.max_document_bytes)
            .await
            .map_err(|error| {
                if error == StoreError::Missing {
                    StoreError::Corrupt
                } else {
                    error
                }
            })?
            .ok_or(StoreError::Invalid)
    }
    // Inspection needs to reject oversized selected content before copying its
    // bytes. Expiry and length/bytes checks share the same read transaction.
    pub(crate) async fn artifact_bytes_limited(
        &self,
        id: ArtifactId,
        reference: Digest,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let limits = self.config.limits.clone();
        self.connection
            .call(move |db| -> Result<Option<Vec<u8>>, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
                if retention::expired(&tx, id, &limits)?.is_some() {
                    return Err(StoreError::Expired);
                }
                let length = blob_length(&tx, reference)?;
                if length > limits.max_document_bytes {
                    return Err(StoreError::Invalid);
                }
                if length > max_bytes {
                    return Ok(None);
                }
                read_blob(&tx, reference, &limits).map(Some)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}

fn decode_metadata(
    bytes: &[u8],
    id: ArtifactId,
    limits: &Limits,
) -> Result<ArtifactMetadata, StoreError> {
    let value = cbor::decode(bytes, limits)
        .map_err(ArtifactError::from)
        .map_err(artifact_error)?;
    let metadata = ArtifactMetadata::from_value(&value, limits).map_err(artifact_error)?;
    if metadata.artifact_id() != id {
        return Err(StoreError::Corrupt);
    }
    Ok(metadata)
}
fn blob_length(tx: &rusqlite::Transaction<'_>, reference: Digest) -> Result<usize, StoreError> {
    let length: i64 = tx
        .query_row(
            "SELECT length(value_bytes) FROM value_blobs WHERE blob_digest=?1",
            [reference.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(StoreError::Missing)?;
    usize::try_from(length).map_err(|_| StoreError::Corrupt)
}
fn read_blob(
    tx: &rusqlite::Transaction<'_>,
    reference: Digest,
    limits: &Limits,
) -> Result<Vec<u8>, StoreError> {
    let mut statement = tx.prepare("SELECT value_bytes FROM value_blobs WHERE blob_digest=?1")?;
    let mut rows = statement.query([reference.to_string()])?;
    let row = rows.next()?.ok_or(StoreError::Corrupt)?;
    let bytes = row.get_ref(0)?.as_blob().map_err(|_| StoreError::Corrupt)?;
    if bytes.len() > limits.max_document_bytes {
        return Err(StoreError::Invalid);
    }
    if htlk_executable::digest::hash_bytes(bytes) != reference {
        return Err(StoreError::Corrupt);
    }
    Ok(bytes.to_vec())
}
/// Verify proposals before admitting database work. All accepting writers take
/// shared content-address locks in digest order.
pub(super) fn prepare_blobs(
    blobs: &mut [PreparedArtifact],
    limits: &Limits,
) -> Result<(), StoreError> {
    for blob in &*blobs {
        if blob.bytes().len() > limits.max_document_bytes {
            return Err(StoreError::Invalid);
        }
        blob.metadata()
            .verify_value(blob.bytes(), limits)
            .map_err(artifact_error)?;
    }
    blobs.sort_unstable_by_key(|blob| blob.metadata().storage_reference());
    Ok(())
}

pub(super) fn stage_blobs(
    tx: &rusqlite::Transaction<'_>,
    blobs: &[PreparedArtifact],
) -> Result<(), StoreError> {
    let mut previous = None;
    for blob in blobs {
        let reference = blob.metadata().storage_reference();
        let bytes = blob.bytes();
        if let Some((digest, old)) = previous
            && digest == reference
        {
            if old != bytes {
                return Err(StoreError::Corrupt);
            }
            continue;
        }
        stage_bytes(tx, reference, bytes)?;
        previous = Some((reference, bytes));
    }
    Ok(())
}

fn stage_bytes(
    tx: &rusqlite::Transaction<'_>,
    reference: Digest,
    bytes: &[u8],
) -> Result<(), StoreError> {
    let reference = reference.to_string();
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO value_blobs(blob_digest,value_bytes) VALUES(?1,?2)",
        params![reference, bytes],
    )?;
    if inserted == 0 {
        let exact = tx.query_row(
            "SELECT value_bytes=?2 FROM value_blobs WHERE blob_digest=?1",
            params![reference, bytes],
            |row| row.get::<_, bool>(0),
        )?;
        if !exact {
            return Err(StoreError::Corrupt);
        }
    }
    Ok(())
}

pub(super) fn artifact_error(error: ArtifactError) -> StoreError {
    match error {
        ArtifactError::Limit => StoreError::Invalid,
        ArtifactError::Codec(error)
            if matches!(
                error.kind(),
                cbor::ErrorKind::LimitExceeded { .. } | cbor::ErrorKind::InvalidLimits
            ) =>
        {
            StoreError::Invalid
        }
        ArtifactError::Identity(crate::identity::IdentityError::Encoding(_)) => StoreError::Invalid,
        ArtifactError::Record(crate::records::RuntimeRecordError::Encoding(_)) => {
            StoreError::Invalid
        }
        _ => StoreError::Corrupt,
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
