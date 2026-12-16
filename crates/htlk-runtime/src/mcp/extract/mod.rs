//! Deterministic bounded extraction of existing JSON documents from admitted tools.
mod parse;
mod scan;
mod selection;

use std::{collections::BTreeMap, fmt};

use htlk_analyzer::{McpValidationError, NativeSchemaError, NativeSchemas};
use htlk_executable::{
    CandidateSelection, ExtractionPolicy, JsonDocument, JsonError, McpResultError,
    cbor::{self, LimitKind, Limits, Map, Value},
    digest::Digest,
};

/// Operational extraction failure. Ordinary absence/ambiguity/exhaustion is a report.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExtractionError {
    /// The outer protocol result was not admissible; no byte salvage is attempted.
    Protocol(McpValidationError),
    /// Invalid host-selected policy.
    Policy(McpResultError),
    /// Native representation failure.
    Codec(cbor::Error),
    /// Native schema-selection engine failure.
    Schema(NativeSchemaError),
    /// An operational JSON conversion failure, not ordinary invalid display text.
    Json(JsonError),
    /// A schema-selection rule requires explicitly linked schema support.
    SchemaUnavailable,
    /// A fallible allocation failed independently of a configured allowance.
    AllocationFailed,
}
impl fmt::Display for ExtractionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(error) => write!(f, "JSON extraction protocol: {error}"),
            Self::Policy(error) => write!(f, "JSON extraction policy: {error}"),
            Self::Codec(error) => write!(f, "JSON extraction codec: {error}"),
            Self::Schema(error) => write!(f, "JSON extraction selection: {error}"),
            Self::Json(error) => write!(f, "JSON extraction conversion: {error}"),
            Self::SchemaUnavailable => {
                f.write_str("JSON extraction schema implementation unavailable")
            }
            Self::AllocationFailed => f.write_str("JSON extraction allocation failed"),
        }
    }
}
impl std::error::Error for ExtractionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(error) => Some(error),
            Self::Policy(error) => Some(error),
            Self::Codec(error) => Some(error),
            Self::Schema(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}
impl From<cbor::Error> for ExtractionError {
    fn from(value: cbor::Error) -> Self {
        Self::Codec(value)
    }
}

/// Strict text discovery boundary; no method interprets prose or executable code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextExtractionMethod {
    /// The complete trimmed text block is one JSON value.
    WholeBlock,
    /// A complete unlabeled/JSON Markdown fence body is one JSON value.
    Fence,
    /// A balanced strict object/array document occurs within display text.
    Embedded,
}
/// Original evidence location. Text offsets are UTF-8 bytes with exclusive ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractionSource {
    /// Original structuredContent, never inserted into the upstream descriptor.
    StructuredContent,
    /// A literal parsed document in one original text block.
    Text {
        /// Protocol content-array index.
        block: u32,
        /// Inclusive original byte start.
        start: usize,
        /// Exclusive original byte end.
        end: usize,
        /// Discovery method.
        method: TextExtractionMethod,
    },
}

/// A distinct canonical value and all retained occurrences.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedCandidate {
    document: JsonDocument,
    sources: Vec<ExtractionSource>,
}
impl ExtractedCandidate {
    /// Immutable strict JSON value and content identity.
    pub fn document(&self) -> &JsonDocument {
        &self.document
    }
    /// All bounded original locations, in deterministic discovery order.
    pub fn sources(&self) -> &[ExtractionSource] {
        &self.sources
    }
}

/// Completion and selection state, distinct from protocol or tool success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractionStatus {
    /// One value was selected under the frozen rule.
    Selected,
    /// No candidate matches the frozen rule.
    None,
    /// Several distinct values match, with no justified unique selection.
    Ambiguous,
    /// Inspection was incomplete; no selection is published.
    Exhausted,
}
/// Bounded parse evidence, separate from graph-visible failure classifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtractionDiagnostic {
    /// Protocol text-block index.
    pub block: u32,
    /// Inclusive attempted JSON byte start.
    pub start: usize,
    /// Exclusive attempted JSON byte end.
    pub end: usize,
    /// Stable redacted category, with no submitted text.
    pub category: &'static str,
}
/// Monotonic deterministic resource charges, suitable for bounded diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractionUsage {
    /// Original text bytes inspected.
    pub inspected_bytes: usize,
    /// Scan, parse, sorting and value-encoding work units.
    pub work: usize,
    /// Total bytes submitted to strict candidate parsing.
    pub parsed_bytes: usize,
    /// Conservative cumulative derived-allocation charges.
    pub allocation_bytes: usize,
    /// Reserved extracted representation, including selected-data duplication.
    pub output_bytes: usize,
    /// Reserved detailed parse-diagnostic storage.
    pub diagnostic_bytes: usize,
}

/// Immutable extraction decision. Exhaustion always withholds selected data.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractionReport {
    candidates: Vec<ExtractedCandidate>,
    selected: Option<usize>,
    status: ExtractionStatus,
    exhausted_limit: Option<&'static str>,
    usage: ExtractionUsage,
    output_limit: usize,
    diagnostics: Vec<ExtractionDiagnostic>,
}
impl ExtractionReport {
    /// Distinct candidates; index `n` has identifier `candidate_n`.
    pub fn candidates(&self) -> &[ExtractedCandidate] {
        &self.candidates
    }
    /// Complete deterministic selection state.
    pub fn status(&self) -> ExtractionStatus {
        self.status
    }
    /// Exhausted allowance, independently of no JSON being found.
    pub fn exhausted_limit(&self) -> Option<&'static str> {
        self.exhausted_limit
    }
    /// Frozen selected candidate index, if any.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }
    /// Normalized data, preserving present JSON null versus absent selection.
    pub fn data(&self) -> Option<&Value> {
        self.selected
            .map(|index| self.candidates[index].document.value())
    }
    /// Cumulative charges; failed reservations do not perform the rejected work.
    pub fn usage(&self) -> ExtractionUsage {
        self.usage
    }
    /// Protected detailed evidence; callers retain source access restrictions.
    pub fn diagnostics(&self) -> &[ExtractionDiagnostic] {
        &self.diagnostics
    }

    /// Builds the canonical envelope's extraction record under both host ceilings.
    ///
    /// # Errors
    /// Returns codec/representation bounds. An allowance smaller than even an
    /// exhausted report cannot publish that report as an accepted envelope.
    pub fn to_value(&self, limits: &Limits) -> Result<Value, ExtractionError> {
        let candidates = self.encode_candidates()?;
        let mut fields = vec![
            (
                "status",
                Value::Text(
                    match self.status {
                        ExtractionStatus::Selected => "selected",
                        ExtractionStatus::None => "none",
                        ExtractionStatus::Ambiguous => "ambiguous",
                        ExtractionStatus::Exhausted => "exhausted",
                    }
                    .into(),
                ),
            ),
            ("candidates", Value::Array(candidates)),
        ];
        if let Some(index) = self.selected {
            fields.push((
                "selected_candidate_id",
                Value::Text(format!("candidate_{index}")),
            ));
        }
        if let Some(limit) = self.exhausted_limit {
            fields.push(("exhausted_limit", Value::Text(limit.into())));
        }
        let value = object(fields)?;
        let effective = Limits {
            max_document_bytes: limits.max_document_bytes.min(self.output_limit),
            max_depth: limits.max_depth,
        };
        cbor::encode(&value, &effective)?;
        Ok(value)
    }
    fn encode_candidates(&self) -> Result<Vec<Value>, ExtractionError> {
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(self.candidates.len())
            .map_err(|_| ExtractionError::AllocationFailed)?;
        for (index, candidate) in self.candidates.iter().enumerate() {
            let mut sources = Vec::new();
            sources
                .try_reserve_exact(candidate.sources.len())
                .map_err(|_| ExtractionError::AllocationFailed)?;
            for source in &candidate.sources {
                sources.push(source_value(*source)?);
            }
            candidates.push(object(vec![
                ("id", Value::Text(format!("candidate_{index}"))),
                ("value", candidate.document.value().clone()),
                ("sources", Value::Array(sources)),
                ("validation", Value::Text("parsed".into())),
            ])?);
        }
        Ok(candidates)
    }
}

/// Extracts existing JSON only after complete protocol admission, without effects.
/// All budgets are cumulative across structured content and every text block.
///
/// # Errors
/// Returns invalid protocol/policy, unavailable schema selection, native engine,
/// or allocation failures. Configured extraction exhaustion is an explicit report.
pub fn extract_mcp_json(
    document: &JsonDocument,
    policy: &ExtractionPolicy,
    schemas: Option<&NativeSchemas>,
    limits: &Limits,
) -> Result<ExtractionReport, ExtractionError> {
    admit(document, policy, schemas, limits)?;
    let mut state = State {
        policy,
        codec: limits,
        ids: BTreeMap::new(),
        report: ExtractionReport {
            candidates: Vec::new(),
            selected: None,
            status: ExtractionStatus::None,
            exhausted_limit: None,
            usage: ExtractionUsage::default(),
            output_limit: policy.limits.output_bytes,
            diagnostics: Vec::new(),
        },
    };
    if !state.reserve("output_bytes", 512) {
        return Ok(state.report);
    }
    let Value::Map(protocol) = document.value() else {
        unreachable!("admitted protocol")
    };
    if let Some(value) = protocol.get("structuredContent") {
        if !state.reserve_original(value, 0) {
            return Ok(state.report);
        }
        let value = JsonDocument::from_value(value, limits).map_err(ExtractionError::Json)?;
        state.retain(value, ExtractionSource::StructuredContent)?;
    }
    state.blocks(protocol)?;
    if !state.exhausted() {
        state.select(schemas)?;
    }
    Ok(state.report)
}
fn admit(
    document: &JsonDocument,
    policy: &ExtractionPolicy,
    schemas: Option<&NativeSchemas>,
    limits: &Limits,
) -> Result<(), ExtractionError> {
    policy.to_value(limits).map_err(ExtractionError::Policy)?;
    crate::validate_mcp_tool_result(document, limits).map_err(ExtractionError::Protocol)?;
    if let CandidateSelection::Schema(schema) = &policy.selection {
        let schemas = schemas.ok_or(ExtractionError::SchemaUnavailable)?;
        if !schemas.has_schema_type(schema) {
            return Err(ExtractionError::Schema(NativeSchemaError::UnknownRoot));
        }
    }
    Ok(())
}
struct State<'a> {
    policy: &'a ExtractionPolicy,
    codec: &'a Limits,
    ids: BTreeMap<Digest, usize>,
    report: ExtractionReport,
}
impl State<'_> {
    fn blocks(&mut self, protocol: &Map) -> Result<(), ExtractionError> {
        let Some(Value::Array(blocks)) = protocol.get("content") else {
            unreachable!("admitted protocol")
        };
        for (index, block) in blocks.iter().enumerate() {
            if self.exhausted() {
                break;
            }
            let Value::Map(block) = block else {
                unreachable!("admitted content")
            };
            if block.get("type") != Some(&Value::Text("text".into())) {
                continue;
            }
            let Some(Value::Text(text)) = block.get("text") else {
                unreachable!("admitted text")
            };
            if !self.reserve("inspected_bytes", text.len()) {
                break;
            }
            let index = u32::try_from(index).map_err(|_| {
                ExtractionError::Policy(McpResultError::Shape("content block index"))
            })?;
            self.text(text, index)?;
        }
        Ok(())
    }
    fn reserve_original(&mut self, value: &Value, depth: usize) -> bool {
        if depth > self.policy.limits.depth.min(self.codec.max_depth) {
            self.exhaust("depth");
            return false;
        }
        if !self.reserve("work", 1) || !self.reserve("allocation_bytes", 128) {
            return false;
        }
        match value {
            Value::Text(value) => {
                self.reserve("work", value.len())
                    && self.reserve("allocation_bytes", value.len().saturating_mul(16))
            }
            Value::Array(values) => values
                .iter()
                .all(|value| self.reserve_original(value, depth + 1)),
            Value::Map(values) => values
                .iter()
                .all(|(key, value)| self.reserve_member(key, value, depth)),
            _ => true,
        }
    }
    fn reserve_member(&mut self, key: &str, value: &Value, depth: usize) -> bool {
        self.reserve("work", key.len())
            && self.reserve(
                "allocation_bytes",
                key.len().saturating_mul(16).saturating_add(128),
            )
            && self.reserve_original(value, depth + 1)
    }
    fn exhausted(&self) -> bool {
        self.report.exhausted_limit.is_some()
    }
    fn exhaust(&mut self, limit: &'static str) {
        if !self.exhausted() {
            self.report.exhausted_limit = Some(limit);
        }
        self.report.selected = None;
        self.report.status = ExtractionStatus::Exhausted;
    }
    fn reserve(&mut self, name: &'static str, amount: usize) -> bool {
        if self.exhausted() {
            return false;
        }
        let l = &self.policy.limits;
        let (used, maximum) = match name {
            "inspected_bytes" => (&mut self.report.usage.inspected_bytes, l.inspected_bytes),
            "work" => (&mut self.report.usage.work, l.work),
            "parsed_bytes" => (&mut self.report.usage.parsed_bytes, l.parsed_bytes),
            "allocation_bytes" => (&mut self.report.usage.allocation_bytes, l.allocation_bytes),
            "output_bytes" => (&mut self.report.usage.output_bytes, l.output_bytes),
            "diagnostic_bytes" => (&mut self.report.usage.diagnostic_bytes, l.diagnostic_bytes),
            _ => unreachable!("fixed extraction counter"),
        };
        if let Some(next) = used.checked_add(amount).filter(|next| *next <= maximum) {
            *used = next;
            true
        } else {
            self.exhaust(name);
            false
        }
    }
}
fn source_value(source: ExtractionSource) -> Result<Value, ExtractionError> {
    Ok(match source {
        ExtractionSource::StructuredContent => object(vec![
            ("origin", Value::Text("structured_content".into())),
            ("method", Value::Text("structured_content".into())),
        ])?,
        ExtractionSource::Text {
            block,
            start,
            end,
            method,
        } => {
            object(vec![
                ("origin", Value::Text("text".into())),
                (
                    "method",
                    Value::Text(
                        match method {
                            TextExtractionMethod::WholeBlock => "whole_block",
                            TextExtractionMethod::Fence => "fence",
                            TextExtractionMethod::Embedded => "embedded",
                        }
                        .into(),
                    ),
                ),
                ("content_block_index", Value::Integer(i64::from(block))),
                (
                    "byte_start",
                    Value::Integer(i64::try_from(start).map_err(|_| {
                        ExtractionError::Policy(McpResultError::Shape("source span"))
                    })?),
                ),
                (
                    "byte_end",
                    Value::Integer(i64::try_from(end).map_err(|_| {
                        ExtractionError::Policy(McpResultError::Shape("source span"))
                    })?),
                ),
            ])?
        }
    })
}
fn object(fields: Vec<(&str, Value)>) -> Result<Value, ExtractionError> {
    Ok(Value::Map(Map::try_from_entries(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value)),
    )?))
}
