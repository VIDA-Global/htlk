//! Detached, protected source locations and descriptions, outside execution identity.
use crate::{
    Authorization, HostContext, Runtime, RuntimeError, failure::FailureCode,
    records::SecurityLabels,
};
use htlk_executable::{
    CanonicalDocument, ExecutableEnvelope, JsonPointer,
    cbor::{self, Limits, Map, Value},
    digest::{Digest, hash_bytes},
    record_accounting::RecordAccounting,
};
mod attachments;
mod decode;
mod encode;
#[cfg(test)]
mod tests;

/// Authored source identity or an explicitly generated record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceOrigin {
    /// Standalone source, identified by the sidecar provenance digest.
    Inline,
    /// Exact source-package module/file mapping.
    Module {
        /// Immutable source package identity.
        package_digest: Digest,
        /// Logical module key.
        module_path: String,
        /// Manifest-mapped source file key.
        source_path: String,
    },
    /// Generated wrapper/binding, with no invented authored byte span.
    Synthetic {
        /// Human-readable generation reason, never executable instructions.
        reason: String,
    },
}

/// One canonical-record-to-source association. Several origins may share a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEntry {
    /// RFC 6901 pointer into the canonical executable document.
    pub canonical_path: JsonPointer,
    /// Immutable authored location or generated marker.
    pub origin: SourceOrigin,
    /// Exclusive UTF-8 byte range for authored locations; None for synthetic ones.
    pub span: Option<(u64, u64)>,
    /// Original declaration, when available.
    pub declaration_name: Option<String>,
    /// Nonsemantic description, separate from graph code and failure messages.
    pub description: Option<String>,
}

/// Immutable host source report, independently keyed by provenance and graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSidecar {
    /// Source package/report identity, independent of executable fingerprint.
    pub provenance: Digest,
    /// Bounded location/description inventory; multiple source origins are retained.
    pub entries: Vec<SourceEntry>,
}

/// Authorized detached source attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAttachment {
    /// Immutable digest of the protected stored attachment.
    pub id: Digest,
    /// Actual authenticated publisher, not a source-authored claim.
    pub attached_by: String,
    /// Frozen trusted source metadata protection.
    pub labels: SecurityLabels,
    /// Original source report.
    pub sidecar: SourceSidecar,
}

/// A bounded provenance cursor page; denied source metadata is omitted.
#[derive(Clone, Debug)]
pub struct SourcePage {
    /// Authorized source reports from this page.
    pub sources: Vec<SourceAttachment>,
    /// Exclusive opaque provenance cursor; None ends this pass.
    pub next: Option<Digest>,
}

impl Runtime {
    pub(crate) async fn registered_document(
        &self,
        fingerprint: Digest,
    ) -> Result<(Vec<u8>, CanonicalDocument), RuntimeError> {
        let bytes = self.registrations()?.graph_bytes(fingerprint).await?;
        self.decode_document(fingerprint, bytes)
    }

    fn decode_document(
        &self,
        fingerprint: Digest,
        bytes: Vec<u8>,
    ) -> Result<(Vec<u8>, CanonicalDocument), RuntimeError> {
        let envelope = ExecutableEnvelope::decode(&bytes, &self.config.limits)
            .map_err(RuntimeError::corrupt)?;
        if envelope.fingerprint() != fingerprint {
            return Err(corrupt());
        }
        let document = CanonicalDocument::decode(envelope.payload(), &self.config.limits)
            .map_err(RuntimeError::corrupt)?;
        Ok((bytes, document))
    }

    pub(crate) async fn source_document(
        &self,
        fingerprint: Digest,
    ) -> Result<std::sync::Arc<CanonicalDocument>, RuntimeError> {
        #[cfg(feature = "postgres")]
        if let Some(doc) = self
            .store
            .documents
            .current_canonical(&self.store, fingerprint, &self.config.limits)
            .await?
        {
            return Ok(doc);
        }
        let bytes = self.store.graph_bytes(fingerprint).await?;
        self.store
            .documents
            .canonical(fingerprint, bytes, &self.config.limits)
            .map_err(RuntimeError::corrupt)
    }
}

fn invalid() -> RuntimeError {
    RuntimeError::failure(FailureCode::Input)
}

fn corrupt() -> RuntimeError {
    RuntimeError::failure(FailureCode::Digest)
}

fn field<'a>(map: &'a Map, name: &str) -> Result<&'a Value, RuntimeError> {
    map.get(name).ok_or_else(corrupt)
}

fn text(value: &Value) -> Result<&str, RuntimeError> {
    if let Value::Text(value) = value {
        Ok(value)
    } else {
        Err(corrupt())
    }
}

fn object<const N: usize>(entries: [(&str, Value); N]) -> Result<Value, RuntimeError> {
    Ok(Value::Map(Map::try_from_entries(
        entries.into_iter().map(|(k, v)| (k.into(), v)),
    )?))
}
