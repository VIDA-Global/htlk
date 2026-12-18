//! Only read artifact bytes after current content authorization.
use super::*;

impl Inspector {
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
        if max_bytes == 0
            || max_bytes
                > self
                    .limits()
                    .max_document_bytes
                    .min(self.store.options().inspection_content_bytes)
        {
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
        if kind == ContentKind::ArtifactValue {
            return self.artifact_content(selected.protection, max_bytes).await;
        }
        self.inline_content(snapshot, selected, max_bytes)
    }

    async fn artifact_content(
        &self,
        protection: Protection,
        max_bytes: usize,
    ) -> Result<ContentResult> {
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
            Ok(None) => return Ok(ContentResult::Unavailable(UnavailableReason::TooLarge)),
            Err(StoreError::Expired) => {
                return Ok(ContentResult::Unavailable(UnavailableReason::Expired));
            },
            Err(StoreError::Missing) => {
                return Ok(ContentResult::Unavailable(UnavailableReason::NotRetained));
            },
            Err(error) => return Err(error.into()),
        };
        let value = metadata
            .verify_value(&bytes, self.limits())
            .map_err(|_| InspectionError::Corrupt)?;
        Ok(ContentResult::Available(Box::new(ProtectedContent {
            value: ContentValue::Artifact(AuthorizedValue {
                metadata: metadata.clone(),
                value,
            }),
            protection,
        })))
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
