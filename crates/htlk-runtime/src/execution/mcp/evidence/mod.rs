//! Protected immutable normalization decisions and explicit bounded evidence reads.

#[cfg(all(test, feature = "sqlite"))]
pub(super) mod fixtures;
mod inspect;
mod record;
use crate::execution::{AttemptView, NodeView, model::*};
use crate::{
    Authorization, HostContext, NormalizedToolResult, Runtime, RuntimeError,
    ToolNormalizationError,
    failure::FailureCode,
    identity::{AttemptId, InvocationId, RunId},
    mcp::McpDelivery,
    records::SecurityLabels,
    store::{RecordFamily, StoredRecord},
};
use htlk_executable::{
    JsonDocument, McpBinding, McpBindingKind, Operation,
    cbor::{self, Limits, Value},
    digest::{Digest, hash_bytes},
};
pub(super) use record::{Observation, validate_record};

/// Protocol operation category, independent of whether its result was accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpEvidenceKind {
    /// Tool call; tool normalization may additionally be reconstructed.
    Tool,
    /// Prompt retrieval; messages remain data.
    Prompt,
    /// Fixed resource read.
    Resource,
    /// Expanded resource-template read.
    ResourceTemplate,
}

/// Which correlated response object the protected raw bytes represent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpEvidencePayload {
    /// The JSON-RPC result object; tool normalization may apply.
    Result,
    /// The JSON-RPC error object, including protected code/message/data.
    ProtocolError,
}

/// Authorized evidence, not a successful output artifact or permission to retry.
#[derive(Clone)]
pub struct McpEvidenceView {
    /// Actual protocol operation category from the original admitted binding.
    pub kind: McpEvidenceKind,
    /// Actual raw response category, absent when no response bytes were retained.
    pub payload_kind: Option<McpEvidencePayload>,
    /// Original run, unchanged through extension.
    pub run_id: RunId,
    /// Original MCP invocation.
    pub invocation_id: InvocationId,
    /// Exact one-based attempt selected by the caller.
    pub attempt_id: AttemptId,
    /// Unioned trusted evidence/outcome protection.
    pub labels: SecurityLabels,
    /// Frozen transport delivery evidence.
    pub delivery: Option<McpDelivery>,
    /// Whether a matching response was received, independent of data acceptance.
    pub response_received: bool,
    /// Conservative external-effect uncertainty, never inferred away from parsing.
    pub effect_outcome_uncertain: bool,
    /// Immutable persisted normalization metadata, if it fits the requested bound.
    pub recorded_normalization: Option<Value>,
    /// Exact original byte identity, including when only a prefix is returned.
    pub raw_digest: Option<Digest>,
    /// Authorized response-payload bytes or a clearly marked bounded prefix.
    /// `payload_kind` distinguishes result data from protected JSON-RPC errors.
    pub raw_response: Option<Vec<u8>>,
    /// Original bytes were not returned completely.
    pub raw_truncated: bool,
    /// Reconstructed tool evidence, including failed-tool JSON candidates. Absent
    /// for prompts and resources; their exact protected bytes remain inspectable.
    pub normalized: Option<NormalizedToolResult>,
    /// Complete reconstructed evidence did not fit the remaining response budget.
    pub normalized_truncated: bool,
    /// The original recorded attempt/normalization failure, if any.
    pub failure_code: Option<FailureCode>,
    /// A separate local reconstruction failure; cannot change the recorded outcome.
    pub reconstruction_failure: Option<FailureCode>,
}

impl std::fmt::Debug for McpEvidenceView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpEvidenceView")
            .field("attempt_id", &self.attempt_id)
            .field("raw_bytes", &self.raw_response.as_ref().map(Vec::len))
            .field("raw_truncated", &self.raw_truncated)
            .field("failure_code", &self.failure_code)
            .field("reconstruction_failure", &self.reconstruction_failure)
            .finish_non_exhaustive()
    }
}

pub(super) fn record_id(attempt: &str) -> String {
    format!("{attempt}:normalization")
}

pub(super) fn assess(
    runtime: &Runtime,
    executable: &crate::VerifiedExecutable<'_>,
    binding: &McpBinding,
    raw: &[u8],
) -> Result<NormalizedToolResult, ToolNormalizationError> {
    let document = JsonDocument::new(raw, &runtime.config.limits).map_err(|error| {
        ToolNormalizationError::Extraction(crate::ExtractionError::Protocol(
            htlk_analyzer::McpValidationError::Json(error),
        ))
    })?;
    crate::normalize_mcp_tool_result(
        &document,
        binding,
        executable.schemas(),
        &runtime.config.limits,
        &executable.policy().fields().evaluator_limits,
    )
}

pub(super) fn binding_for_view<'a>(
    document: &'a htlk_executable::CanonicalDocument,
    view: &NodeView,
    limits: &Limits,
) -> Result<&'a McpBinding, RuntimeError> {
    let tokens = view.canonical_path.tokens();
    if tokens.len() != 4 || tokens[0] != "scopes" || tokens[2] != "nodes" {
        return Err(err());
    }
    let scope: Digest = tokens[1].parse().map_err(RuntimeError::invariant)?;
    let index: usize = tokens[3].parse().map_err(RuntimeError::invariant)?;
    let node = document
        .fields()
        .scopes
        .get(&scope)
        .and_then(|scope| scope.fields().nodes.get(index))
        .ok_or_else(err)?;
    if node.digest(limits).map_err(RuntimeError::invariant)? != view.definition_digest
        || node.id().as_str() != view.local_id
    {
        return Err(RuntimeError::failure(FailureCode::Digest));
    }
    let Operation::Mcp { binding, .. } = &node.fields().operation else {
        return Err(RuntimeError::failure(FailureCode::Input));
    };
    document.fields().bindings.get(binding).ok_or_else(err)
}

pub(super) fn tool_binding_for_view<'a>(
    document: &'a htlk_executable::CanonicalDocument,
    view: &NodeView,
    limits: &Limits,
) -> Result<&'a McpBinding, RuntimeError> {
    let binding = binding_for_view(document, view, limits)?;
    if !matches!(binding.kind(), McpBindingKind::Tool { .. }) {
        return Err(RuntimeError::failure(FailureCode::Input));
    }
    Ok(binding)
}
