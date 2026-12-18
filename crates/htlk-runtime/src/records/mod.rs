//! Immutable runtime manifests and lifecycle vocabulary. Record construction
//! establishes representation only; the coordinator supplies authorization,
//! accepted-artifact integrity and transactional authority.

mod labels;
mod manifest;
#[cfg(test)]
mod tests;
use crate::{
    failure::RuntimeFailure,
    identity::{self, ArtifactId, IdentityError, ValueDigest},
};
use htlk_executable::{
    Identifier, PortTable,
    cbor::{self, Limits, Map, Value},
    digest::Digest,
    record_accounting::{EncodingLimitError, RecordAccounting},
};
pub use labels::SecurityLabels;
pub use manifest::{InputManifest, ManifestEntry};
use std::{fmt, sync::Arc};

/// The six permitted invocation lifecycle states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvocationStatus {
    /// Waiting for guard and complete input admission.
    Pending,
    /// Admitted; may include retries, approvals and external waiting.
    Active,
    /// Complete outputs accepted atomically.
    Succeeded,
    /// Immutable terminal failure.
    Failed,
    /// False guard or required-input absence.
    Skipped,
    /// Intentionally stopped.
    Cancelled,
}

impl InvocationStatus {
    /// Whether the outcome can no longer change.
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::Active)
    }

    /// Stable stored and inspection spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }

    /// Checks the specification lifecycle. Retrying occurs inside active; duplicate
    /// accepted commands return receipts rather than applying another transition.
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Pending,
                Self::Active | Self::Skipped | Self::Failed | Self::Cancelled
            ) | (
                Self::Active,
                Self::Succeeded | Self::Failed | Self::Cancelled
            )
        )
    }
}

/// Run outcomes; blocked is a derived observation, not a lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// The active root is unfinished.
    Running,
    /// The active root committed a successful boundary.
    Succeeded,
    /// The active root failed.
    Failed,
    /// The run was cancelled.
    Cancelled,
}

impl RunStatus {
    /// Whether the active-root result is immutable.
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }

    /// Stable stored and inspection spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Only a running run may acquire a terminal result.
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(self, Self::Running) && next.is_terminal()
    }
}

/// Source availability for reduction; unavailable is never optional absence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceState {
    /// Producer has not committed an outcome.
    Pending,
    /// Producer committed an accepted artifact.
    Value(ArtifactId),
    /// Optional omission or skipped producer.
    Absent,
    /// Failed/cancelled producer, with immutable causal outcome.
    Unavailable(RuntimeFailure),
}

/// Tagged host input. Artifact references do not become application handles.
#[derive(Clone, PartialEq)]
pub enum InputValue {
    /// Direct native value, including ordinary JSON objects and present null.
    Inline(Value),
    /// Existing accepted artifact requiring authorization/integrity/type checks.
    Artifact(ArtifactId),
}

impl fmt::Debug for InputValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inline(_) => f.write_str("InputValue::Inline([redacted])"),
            Self::Artifact(id) => f.debug_tuple("InputValue::Artifact").field(id).finish(),
        }
    }
}

impl InputValue {
    /// Decodes the closed `kind` variant without interpreting ordinary object data
    /// as an artifact handle or granting the referenced artifact any authority.
    ///
    /// # Errors
    /// Returns unknown/extra fields, invalid digest or complete value limits.
    pub fn from_value(value: &Value, limits: &Limits) -> Result<Self, RuntimeRecordError> {
        RecordAccounting::new(limits)?.value(value, 0)?;
        let Value::Map(fields) = value else {
            return Err(RuntimeRecordError::Input);
        };
        if fields.len() != 2 {
            return Err(RuntimeRecordError::Input);
        }
        match fields.get("kind") {
            Some(Value::Text(kind)) if kind == "inline" => fields
                .get("value")
                .cloned()
                .map(Self::Inline)
                .ok_or(RuntimeRecordError::Input),
            Some(Value::Text(kind)) if kind == "artifact" => match fields.get("artifact_id") {
                Some(Value::Text(id)) => id
                    .parse()
                    .map(Self::Artifact)
                    .map_err(|_| RuntimeRecordError::Input),
                _ => Err(RuntimeRecordError::Input),
            },
            _ => Err(RuntimeRecordError::Input),
        }
    }

    /// Encodes the explicit host variant under complete record limits.
    ///
    /// # Errors
    /// Returns byte/depth or codec failures before copying inline value data.
    pub fn to_value(&self, limits: &Limits) -> Result<Value, RuntimeRecordError> {
        let (kind, key, value) = match self {
            Self::Inline(value) => ("inline", "value", std::borrow::Cow::Borrowed(value)),
            Self::Artifact(id) => (
                "artifact",
                "artifact_id",
                std::borrow::Cow::Owned(Value::Text(id.to_string())),
            ),
        };
        let mut accounting = RecordAccounting::new(limits)?;
        accounting.collection(2, 0)?;
        accounting.text("kind", 1)?;
        accounting.text(kind, 1)?;
        accounting.text(key, 1)?;
        accounting.value(&value, 1)?;
        let fields = [
            ("kind".into(), Value::Text(kind.into())),
            (key.into(), value.into_owned()),
        ];
        Ok(Value::Map(Map::try_from_entries(fields)?))
    }
}

/// Runtime metadata conversion/admission failure, retaining no submitted values.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeRecordError {
    /// Input manifest is incomplete, duplicated, unknown or missing a required value.
    Manifest,
    /// Host input variant is malformed.
    Input,
    /// Stored content-equivalence metadata differs from its frozen hash.
    Integrity,
    /// Codec configuration/allocation failed.
    Codec(cbor::Error),
    /// Aggregate encoded metadata byte/depth limit failed.
    Encoding(EncodingLimitError),
    /// Canonical identity preimage failed.
    Identity(IdentityError),
    /// Port/type metadata representation failed.
    Type(htlk_executable::TypeError),
}

impl fmt::Display for RuntimeRecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest => f.write_str("input manifest does not exactly match admitted ports"),
            Self::Input => f.write_str("invalid tagged runtime input"),
            Self::Integrity => f.write_str("runtime checkpoint hash mismatch"),
            Self::Codec(e) => write!(f, "runtime record encoding: {e}"),
            Self::Encoding(e) => write!(f, "runtime record: {e}"),
            Self::Identity(e) => write!(f, "runtime record identity: {e}"),
            Self::Type(e) => write!(f, "runtime record type: {e}"),
        }
    }
}

impl std::error::Error for RuntimeRecordError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Manifest | Self::Input | Self::Integrity => None,
            Self::Codec(e) => Some(e),
            Self::Encoding(e) => Some(e),
            Self::Identity(e) => Some(e),
            Self::Type(e) => Some(e),
        }
    }
}

impl From<cbor::Error> for RuntimeRecordError {
    fn from(e: cbor::Error) -> Self {
        Self::Codec(e)
    }
}

impl From<EncodingLimitError> for RuntimeRecordError {
    fn from(e: EncodingLimitError) -> Self {
        Self::Encoding(e)
    }
}

impl From<IdentityError> for RuntimeRecordError {
    fn from(e: IdentityError) -> Self {
        Self::Identity(e)
    }
}

impl From<htlk_executable::TypeError> for RuntimeRecordError {
    fn from(e: htlk_executable::TypeError) -> Self {
        Self::Type(e)
    }
}
