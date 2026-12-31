//! Only read artifact bytes after current content authorization.
use super::*;

/// Verified original canonical bytes and the protection required for delivery.
#[derive(Clone)]
pub struct OriginalArtifact {
    pub(super) bytes: Vec<u8>,
    /// Original metadata and current selection's protection labels.
    pub protection: Protection,
}

impl OriginalArtifact {
    /// Borrow the complete retained representation without re-encoding it.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for OriginalArtifact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OriginalArtifact")
            .field("byte_length", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// Authorized original read; unavailable content is never truncated.
#[derive(Clone, Debug)]
pub enum OriginalArtifactResult {
    /// The stored bytes passed both storage and typed identity checks.
    Available(Box<OriginalArtifact>),
    /// Current retention or the requested size precludes delivery.
    Unavailable(UnavailableReason),
}

impl Inspector {
    /// Explicitly replace the store inspection ceiling for original bytes only.
    /// This trusted host choice can replace the default 64 MiB up to the codec limit.
    /// It grants no discovery or content authority and changes no stored state.
    ///
    /// # Errors
    /// Rejects zero or a size above the store document limit.
    pub fn with_original_artifact_limit(mut self, bytes: usize) -> Result<Self> {
        if bytes == 0 || bytes > self.limits().max_document_bytes {
            return Err(InspectionError::InvalidRequest);
        }
        self.original_bytes = bytes;
        Ok(self)
    }

    /// Read one unchanged retained artifact after current discovery and artifact
    /// content authorization. The snapshot pins neither permission nor retention.
    /// No position advances and no retention hold is created.
    ///
    /// # Errors
    /// Rejects invalid pins, non-artifacts, zero or excessive bounds, denial,
    /// integrity failures and storage errors. Absence is an availability result.
    pub async fn read_original_artifact(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        reference: &Reference,
        max_bytes: usize,
    ) -> Result<OriginalArtifactResult> {
        if max_bytes > self.original_bytes {
            return Err(InspectionError::InvalidRequest);
        }
        let selected = self
            .authorized_content(
                context,
                snapshot,
                reference,
                ContentKind::ArtifactValue,
                max_bytes,
            )
            .await?;
        let protection = selected.protection;
        Ok(
            match self.verified_artifact(&protection, max_bytes).await? {
                Ok((bytes, _)) => OriginalArtifactResult::Available(Box::new(OriginalArtifact {
                    bytes,
                    protection,
                })),
                Err(reason) => OriginalArtifactResult::Unavailable(reason),
            },
        )
    }

    /// Read exactly one full selected payload or accepted artifact value. Discovery
    /// and content are checked before blob access; structure permission is independent.
    /// `max_bytes` bounds canonical encoded content, including record/event wrappers.
    ///
    /// # Errors
    /// Returns denial, invalid selection/byte bound/reference, unknown entity, corruption, or storage failure.
    pub async fn read_content(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        reference: &Reference,
        kind: ContentKind,
        max_bytes: usize,
    ) -> Result<ContentResult> {
        if max_bytes > self.store.options().inspection_content_bytes {
            return Err(InspectionError::InvalidRequest);
        }
        let selected = self
            .authorized_content(context, snapshot, reference, kind, max_bytes)
            .await?;
        if kind != ContentKind::ArtifactValue {
            return self.inline_content(snapshot, selected, max_bytes);
        }
        let protection = selected.protection;
        Ok(
            match self.verified_artifact(&protection, max_bytes).await? {
                Ok((_, value)) => ContentResult::Available(Box::new(ProtectedContent {
                    value: ContentValue::Artifact(value),
                    protection,
                })),
                Err(reason) => ContentResult::Unavailable(reason),
            },
        )
    }

    async fn authorized_content(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        reference: &Reference,
        kind: ContentKind,
        max_bytes: usize,
    ) -> Result<Selected> {
        if max_bytes == 0 || max_bytes > self.limits().max_document_bytes {
            return Err(InspectionError::InvalidRequest);
        }
        self.check_reference(context, snapshot, reference).await?;
        self.check_discovery(context, snapshot, reference)?;
        let selected = self.load(snapshot, reference).await?;
        let target = selected.target(snapshot, reference);
        self.check_discovery(context, snapshot, reference)?;
        if !self.policy.content(context, &target, kind) {
            return Err(InspectionError::Denied);
        }
        Ok(selected)
    }

    async fn verified_artifact(
        &self,
        protection: &Protection,
        max_bytes: usize,
    ) -> Result<std::result::Result<(Vec<u8>, AuthorizedValue), UnavailableReason>> {
        let Some(metadata) = protection.artifact.as_ref() else {
            return Err(InspectionError::InvalidRequest);
        };
        let bytes = match self
            .store
            .artifact_bytes_limited(
                metadata.artifact_id(),
                metadata.storage_reference(),
                max_bytes,
            )
            .await
        {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(Err(UnavailableReason::TooLarge)),
            Err(StoreError::Expired) => {
                return Ok(Err(UnavailableReason::Expired));
            },
            Err(StoreError::Missing) => {
                return Ok(Err(UnavailableReason::NotRetained));
            },
            Err(error) => return Err(error.into()),
        };
        let value = metadata
            .verify_value(&bytes, self.limits())
            .map_err(|_| InspectionError::Corrupt)?;
        Ok(Ok((
            bytes,
            AuthorizedValue {
                metadata: metadata.clone(),
                value,
            },
        )))
    }

    fn inline_content(
        &self,
        snapshot: &Snapshot,
        selected: Selected,
        max_bytes: usize,
    ) -> Result<ContentResult> {
        let (value, encoded) = if let Some(record) = selected.record {
            let encoded = tokens::record_value(&record);
            (ContentValue::Record(record), encoded)
        } else if let Some(event) = selected.event {
            let encoded = tokens::event_value(&event);
            (ContentValue::Event(event), encoded)
        } else if let Some(definition) = selected.definition {
            (ContentValue::Definition(definition.clone()), definition)
        } else {
            let header = snapshot.stored.header().clone();
            let encoded = tokens::header_value(&header);
            (ContentValue::Run(header), encoded)
        };
        let mut budget = self.limits().clone();
        budget.max_document_bytes = max_bytes;
        if cbor::encode(&encoded, &budget).is_err() {
            return Ok(ContentResult::Unavailable(UnavailableReason::TooLarge));
        }
        Ok(ContentResult::Available(Box::new(ProtectedContent {
            value,
            protection: selected.protection,
        })))
    }
}
