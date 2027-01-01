//! Narrow authorized artifact-read capability, independent of execution services.
use crate::{
    Authorization, HostContext, RuntimeError, RuntimePolicy,
    artifact::{ArtifactError, ArtifactMetadata, AuthorizedValue, PreparedArtifact},
    execution::with_checks,
    failure::FailureCode,
    identity::{ArtifactId, ValueDigest},
    store::{SqliteStore, StoreError},
};
use htlk_executable::{
    BuiltinType, ValueTypeKind,
    cbor::{self, Limits, Value},
    digest::Digest,
};
use std::sync::Arc;

pub(crate) struct ArtifactReader {
    store: SqliteStore,
    policy: Arc<dyn RuntimePolicy>,
    limits: Limits,
}

impl ArtifactReader {
    /// Calculation workers alone can see a proposed predecessor. Apply the
    /// same authorization, metadata limits and value verification as a read.
    /// No public store lookup can see this value before the fenced commit.
    pub(crate) fn proposed(
        &self,
        context: &HostContext,
        artifact: &PreparedArtifact,
    ) -> Result<AuthorizedValue, RuntimeError> {
        let metadata = artifact.metadata();
        self.policy
            .authorize(context, Authorization::ReadArtifact { metadata })?;
        metadata.to_value(&self.limits)?;
        let bytes = artifact.bytes();
        let value = checked(metadata, bytes, &self.limits, || {
            metadata.verify_value(bytes, &self.limits)
        })?;
        Ok(AuthorizedValue {
            metadata: metadata.clone(),
            value,
        })
    }

    pub(crate) fn new(store: SqliteStore, policy: Arc<dyn RuntimePolicy>, limits: Limits) -> Self {
        Self { store, policy, limits }
    }

    pub(crate) async fn read(
        &self,
        context: &HostContext,
        id: ArtifactId,
    ) -> Result<AuthorizedValue, RuntimeError> {
        let metadata = self.store.artifact_metadata(id).await.map_err(|error| {
            if error == StoreError::Missing {
                RuntimeError::failure(FailureCode::Input)
            } else {
                error.into()
            }
        })?;
        self.policy
            .authorize(context, Authorization::ReadArtifact { metadata: &metadata })?;
        metadata.to_value(&self.limits)?;
        let bytes = self
            .store
            .artifact_bytes(id, metadata.storage_reference())
            .await?;
        // artifact_bytes verifies the raw hash, including on a repeat read.
        let value = checked(&metadata, &bytes, &self.limits, || {
            metadata.verify_typed(&bytes, &self.limits)
        })?;
        Ok(AuthorizedValue { metadata, value })
    }
}

// Only successful byte comparisons survive within one speculative batch.
// No decoded value, authorization, metadata or retention decision is reused.
struct CheckKey {
    storage: Digest,
    content: ValueDigest,
    kind: BuiltinType,
    max_bytes: usize,
    max_depth: usize,
}

pub(crate) struct CheckedBytes {
    key: CheckKey,
    bytes: Box<[u8]>,
}

impl CheckedBytes {
    pub(crate) fn matches(
        &self,
        metadata: &ArtifactMetadata,
        bytes: &[u8],
        limits: &Limits,
    ) -> bool {
        self.key.storage == metadata.storage_reference()
            && self.key.content == metadata.content_digest()
            && metadata.value_type().kind() == &ValueTypeKind::Builtin(self.key.kind)
            && self.key.max_bytes == limits.max_document_bytes
            && self.key.max_depth == limits.max_depth
            && self.bytes.as_ref() == bytes
    }
}

fn checked(
    metadata: &ArtifactMetadata,
    bytes: &[u8],
    limits: &Limits,
    verify: impl FnOnce() -> Result<Value, ArtifactError>,
) -> Result<Value, ArtifactError> {
    const BUDGET: usize = 256 * 1024;
    let ValueTypeKind::Builtin(kind) = metadata.value_type().kind() else {
        return verify();
    };
    if !(1024..=BUDGET).contains(&bytes.len()) {
        return verify();
    }
    let hit = with_checks(|checks| {
        checks
            .content
            .iter()
            .any(|item| item.matches(metadata, bytes, limits))
    });
    match hit {
        None => return verify(),
        Some(true) => return Ok(cbor::decode(bytes, limits)?),
        Some(false) => {},
    }
    let value = verify()?;
    with_checks(|checks| {
        let key = CheckKey {
            storage: metadata.storage_reference(),
            content: metadata.content_digest(),
            kind: *kind,
            max_bytes: limits.max_document_bytes,
            max_depth: limits.max_depth,
        };
        let mut size = bytes.len()
            + checks
                .content
                .iter()
                .map(|item| item.bytes.len())
                .sum::<usize>();
        while size > BUDGET || checks.content.len() >= 4 {
            let Some(item) = checks.content.pop_front() else {
                break;
            };
            size -= item.bytes.len();
        }
        checks
            .content
            .push_back(CheckedBytes { key, bytes: bytes.into() });
    });
    Ok(value)
}
