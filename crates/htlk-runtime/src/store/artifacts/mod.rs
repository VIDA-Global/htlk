//! Value bytes may be staged first; only journaled final metadata accepts a value.
use super::*;
use crate::artifact::{ArtifactError, ArtifactMetadata, ArtifactProducer, PreparedArtifact};
use crate::identity::ArtifactId;

#[cfg(feature = "postgres")]
mod ordered;
mod publication;
#[cfg(feature = "postgres")]
pub(super) use ordered::OutputGroup;
mod recovery;
pub(super) use publication::{check_artifact_write, check_output_publication};
#[cfg(feature = "postgres")]
pub(super) use recovery::RECOVERY_PAGE;
pub(crate) use recovery::RecoveryChecks;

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
            .point_read(move |db| accepted_metadata(db, id, &limits))
            .await
            .map_err(StoreError::from_worker)
    }

    // Internal evidence validation only. Host reads must still authorize the
    // metadata before materializing any content. Never reuse across snapshots.
    pub(crate) async fn recovery_artifact(
        &self,
        id: ArtifactId,
        expected: Option<(crate::identity::ValueDigest, crate::records::SecurityLabels)>,
    ) -> Result<(ArtifactMetadata, Vec<u8>), StoreError> {
        let limits = self.config.limits.clone();
        self.connection
            .read(move |db| {
                read_snapshot(db, |db| {
                    let metadata = accepted_metadata(db, id, &limits)?;
                    // Preserve manifest validation order. A mismatched digest or
                    // label set must fail before consulting retention or value bytes.
                    if let Some((digest, labels)) = expected
                        && (metadata.content_digest() != digest
                            || metadata.security_labels() != &labels)
                    {
                        return Err(StoreError::Corrupt);
                    }
                    let bytes = retained_blob(
                        db,
                        id,
                        metadata.storage_reference(),
                        limits.max_document_bytes,
                        &limits,
                    )
                    .map_err(|e| {
                        if e == StoreError::Missing {
                            StoreError::Corrupt
                        } else {
                            e
                        }
                    })?
                    .ok_or(StoreError::Invalid)?;
                    Ok((metadata, bytes))
                })
            })
            .await
            .map_err(StoreError::from_worker)
    }

    // Both backends verify the returned bytes against reference in the
    // selected read snapshot. ArtifactReader relies on this raw hash check.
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
        // The successful PostgreSQL projection already checks expiry,
        // length and bytes in one statement snapshot. Only a positive
        // tombstone needs the full ordered audit in a read transaction.
        #[cfg(feature = "postgres")]
        if self.connection.postgres {
            let bounds = limits.clone();
            let result = self
                .connection
                .point_read(move |db| {
                    projected_blob(
                        db.postgres().ok_or(StoreError::Invalid)?,
                        id,
                        reference,
                        max_bytes,
                        &bounds,
                    )
                })
                .await
                .map_err(StoreError::from_worker);
            if !matches!(result, Err(StoreError::Expired)) {
                return result;
            }
        }
        self.connection
            .read(move |db| {
                read_snapshot(db, |db| {
                    retained_blob(db, id, reference, max_bytes, &limits)
                })
            })
            .await
            .map_err(StoreError::from_worker)
    }
}

// The PostgreSQL read worker already owns a repeatable-read snapshot. Only
// SQLite needs an explicit transaction around this sequence of SELECTs.
fn read_snapshot<T>(
    db: &mut rusqlite::Connection,
    read: impl FnOnce(&rusqlite::Connection) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    #[cfg(feature = "postgres")]
    if db.is_postgres() {
        return read(db);
    }
    let tx = db.transaction()?;
    read(&tx)
}

fn accepted_metadata(
    db: &rusqlite::Connection,
    id: ArtifactId,
    limits: &Limits,
) -> Result<ArtifactMetadata, StoreError> {
    // accepted_artifact_identity guarantees at most one head across all runs.
    let (bytes, finalized): (Vec<u8>, bool) = db
        .query_row(
            "SELECT payload,final FROM records WHERE family='artifact' AND record_id=?1",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(StoreError::Missing)?;
    if !finalized {
        return Err(StoreError::Corrupt);
    }
    decode_metadata(&bytes, id, limits)
}

fn retained_blob(
    tx: &rusqlite::Connection,
    id: ArtifactId,
    reference: Digest,
    max_bytes: usize,
    limits: &Limits,
) -> Result<Option<Vec<u8>>, StoreError> {
    #[cfg(feature = "postgres")]
    if let Some(pg) = tx.postgres() {
        return match projected_blob(pg, id, reference, max_bytes, limits) {
            Err(StoreError::Expired) => match retention::expired(tx, id, limits)? {
                Some(_) => Err(StoreError::Expired),
                None => Err(StoreError::Corrupt),
            },
            result => result,
        };
    }
    local_blob(tx, id, reference, max_bytes, limits)
}

fn local_blob(
    tx: &rusqlite::Connection,
    id: ArtifactId,
    reference: Digest,
    max_bytes: usize,
    limits: &Limits,
) -> Result<Option<Vec<u8>>, StoreError> {
    if retention::expired(tx, id, limits)?.is_some() {
        return Err(StoreError::Expired);
    }
    let length = blob_length(tx, reference)?;
    if length > limits.max_document_bytes {
        return Err(StoreError::Invalid);
    }
    if length > max_bytes {
        return Ok(None);
    }
    read_blob(tx, reference, limits).map(Some)
}

#[cfg(feature = "postgres")]
fn projected_blob(
    pg: &postgres::Database,
    id: ArtifactId,
    reference: Digest,
    max_bytes: usize,
    limits: &Limits,
) -> Result<Option<Vec<u8>>, StoreError> {
    let (expired, length, bytes) = pg.retained_value(
        &id.to_string(),
        &reference.to_string(),
        max_bytes.min(limits.max_document_bytes),
    )?;
    if expired {
        return Err(StoreError::Expired);
    }
    let length =
        usize::try_from(length.ok_or(StoreError::Missing)?).map_err(StoreError::corrupt)?;
    if length > limits.max_document_bytes {
        return Err(StoreError::Invalid);
    }
    if length > max_bytes {
        return Ok(None);
    }
    let bytes = bytes.ok_or(StoreError::Invalid)?;
    if length != bytes.len() || htlk_executable::digest::hash_bytes(&bytes) != reference {
        return Err(StoreError::Corrupt);
    }
    Ok(Some(bytes))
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

fn blob_length(tx: &rusqlite::Connection, reference: Digest) -> Result<usize, StoreError> {
    let length: i64 = tx
        .query_row(
            "SELECT length(value_bytes) FROM value_blobs WHERE blob_digest=?1",
            [reference.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(StoreError::Missing)?;
    usize::try_from(length).map_err(StoreError::corrupt)
}

fn read_blob(
    tx: &rusqlite::Connection,
    reference: Digest,
    limits: &Limits,
) -> Result<Vec<u8>, StoreError> {
    let bytes: Vec<u8> = tx
        .query_row(
            "SELECT value_bytes FROM value_blobs WHERE blob_digest=?1",
            [reference.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(StoreError::Corrupt)?;
    if bytes.len() > limits.max_document_bytes {
        return Err(StoreError::Invalid);
    }
    if htlk_executable::digest::hash_bytes(&bytes) != reference {
        return Err(StoreError::Corrupt);
    }
    Ok(bytes)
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
        },
        ArtifactError::Identity(crate::identity::IdentityError::Encoding(_)) => StoreError::Invalid,
        ArtifactError::Record(crate::records::RuntimeRecordError::Encoding(_)) => {
            StoreError::Invalid
        },
        _ => StoreError::Corrupt,
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
