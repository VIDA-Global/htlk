//! Immutable native result envelopes with independently checked provenance links.

use std::collections::BTreeSet;

use super::policy::{LIMIT_NAMES, closed, get, text};
use crate::{
    JsonDocument, McpResultError,
    cbor::{self, Limits, Map, Value},
};

/// A checked envelope, not proof of tool success, authorization, or schema compliance.
/// Actual protocol and adopted-schema admission remain independent runtime checks.
#[derive(Clone, Debug, PartialEq)]
pub struct McpToolResult {
    document: JsonDocument,
}

impl McpToolResult {
    /// Admits a bounded JSON-compatible envelope and verifies all cross-field links.
    ///
    /// # Errors
    /// Rejects malformed records, invented source spans/values, inconsistent
    /// selection, duplicate candidates/sources, unsafe JSON, or exhausted limits.
    pub fn from_value(value: &Value, limits: &Limits) -> Result<Self, McpResultError> {
        let document = JsonDocument::from_value(value, limits)?;
        validate(document.value(), limits)?;
        Ok(Self { document })
    }

    /// Borrows the complete immutable native value.
    pub fn value(&self) -> &Value {
        self.document.value()
    }

    /// Borrows its canonical JSON representation and content identity.
    pub fn document(&self) -> &JsonDocument {
        &self.document
    }

    /// Produces a bounded native value without defaulting absent data to null.
    ///
    /// # Errors
    /// Returns codec limits if the complete envelope exceeds the supplied bounds.
    pub fn to_value(&self, limits: &Limits) -> Result<Value, McpResultError> {
        cbor::encode(self.value(), limits)?;
        Ok(self.value().clone())
    }

    /// Encodes one canonical native envelope.
    ///
    /// # Errors
    /// Returns codec limits.
    pub fn encode(&self, limits: &Limits) -> Result<Vec<u8>, McpResultError> {
        Ok(cbor::encode(self.value(), limits)?)
    }

    /// Decodes and independently checks one complete canonical envelope.
    ///
    /// # Errors
    /// Returns codec, JSON, provenance, or selection-integrity failures.
    pub fn decode(bytes: &[u8], limits: &Limits) -> Result<Self, McpResultError> {
        Self::from_value(&cbor::decode(bytes, limits)?, limits)
    }
}

fn validate(value: &Value, limits: &Limits) -> Result<(), McpResultError> {
    let result = closed(
        value,
        &["protocol_result", "extraction", "validation"],
        &["data"],
    )?;
    let mut provenance = Provenance::new(get(result, "protocol_result")?, limits)?;
    let extraction = closed(
        get(result, "extraction")?,
        &["status", "candidates"],
        &["selected_candidate_id", "exhausted_limit"],
    )?;
    let candidates = get(extraction, "candidates").and_then(array)?;
    let selected =
        provenance.check_candidates(candidates, extraction.get("selected_candidate_id"))?;
    check_selection(result, extraction, candidates.len(), selected)?;
    assessments(get(result, "validation")?)
}

struct Provenance<'a> {
    protocol: &'a Map,
    blocks: &'a [Value],
    limits: &'a Limits,
    sources: BTreeSet<crate::digest::Digest>,
    inspected: usize,
}

impl<'a> Provenance<'a> {
    fn new(value: &'a Value, limits: &'a Limits) -> Result<Self, McpResultError> {
        let Value::Map(protocol) = value else {
            return shape("protocol result");
        };
        Ok(Self {
            protocol,
            blocks: array(get(protocol, "content")?)?,
            limits,
            sources: BTreeSet::new(),
            inspected: 0,
        })
    }

    fn check_candidates(
        &mut self,
        candidates: &'a [Value],
        selection: Option<&Value>,
    ) -> Result<Option<&'a Value>, McpResultError> {
        let mut distinct = BTreeSet::new();
        let mut selected = None;
        for (index, candidate) in candidates.iter().enumerate() {
            let candidate = closed(candidate, &["id", "value", "sources", "validation"], &[])?;
            let id = candidate_id(candidate, index)?;
            let value = get(candidate, "value")?;
            let document = JsonDocument::from_value(value, self.limits)?;
            if !distinct.insert(document.digest()) {
                return shape("duplicate candidate");
            }
            self.check_sources(candidate, &document)?;
            if selection == Some(id) {
                selected = Some(value);
            }
        }
        Ok(selected)
    }

    fn check_sources(
        &mut self,
        candidate: &Map,
        document: &JsonDocument,
    ) -> Result<(), McpResultError> {
        let sources = array(get(candidate, "sources")?)?;
        if sources.is_empty() {
            return shape("missing candidate source");
        }
        for source in sources {
            let source_identity = crate::digest::hash_bytes(&cbor::encode(source, self.limits)?);
            if !self.sources.insert(source_identity) {
                return shape("duplicate source");
            }
            self.validate_source(source, document)?;
        }
        Ok(())
    }
}

fn candidate_id(candidate: &Map, index: usize) -> Result<&Value, McpResultError> {
    let id = get(candidate, "id")?;
    if text(id)? != format!("candidate_{index}") || text(get(candidate, "validation")?)? != "parsed"
    {
        return shape("candidate identity or validation");
    }
    Ok(id)
}

fn check_selection(
    result: &Map,
    extraction: &Map,
    count: usize,
    selected: Option<&Value>,
) -> Result<(), McpResultError> {
    let status = get(extraction, "status").and_then(text)?;
    match status {
        "selected"
            if selected.is_some()
                && result.get("data") == selected
                && extraction.get("exhausted_limit").is_none() =>
        {
            Ok(())
        },
        "none" | "ambiguous" | "exhausted" => unselected(result, extraction, count, status),
        _ => shape("extraction status or selected data"),
    }
}

fn unselected(
    result: &Map,
    extraction: &Map,
    count: usize,
    status: &str,
) -> Result<(), McpResultError> {
    if result.get("data").is_some() || extraction.get("selected_candidate_id").is_some() {
        return shape("data without complete selection");
    }
    if status == "ambiguous" && count < 2 {
        return shape("ambiguity");
    }
    match (status, extraction.get("exhausted_limit")) {
        ("exhausted", Some(Value::Text(limit))) if LIMIT_NAMES.contains(&limit.as_str()) => Ok(()),
        ("exhausted", _) => shape("exhausted limit"),
        (_, None) => Ok(()),
        _ => shape("unexpected exhausted limit"),
    }
}

fn assessments(value: &Value) -> Result<(), McpResultError> {
    let validation = closed(
        value,
        &["declared_schema", "inferred_schema", "application_schema"],
        &[],
    )?;
    for (key, allowed) in [
        ("declared_schema", &["enforce", "report"][..]),
        ("inferred_schema", &["observe", "enforce"][..]),
        ("application_schema", &["enforce"][..]),
    ] {
        let assessment = closed(get(validation, key)?, &["status"], &["schema", "mode"])?;
        match get(assessment, "status").and_then(text)? {
            "not_configured" if assessment.len() == 1 => (),
            "valid" | "missing" | "invalid" if assessment.len() == 3 => {
                assessment_fields(assessment, allowed)?
            },
            _ => return shape("assessment fields"),
        }
    }
    Ok(())
}

fn assessment_fields(assessment: &Map, allowed: &[&str]) -> Result<(), McpResultError> {
    text(get(assessment, "schema")?)?
        .parse::<crate::digest::Digest>()
        .map_err(|_| McpResultError::Shape("assessment schema digest"))?;
    if !allowed.contains(&text(get(assessment, "mode")?)?) {
        return shape("assessment mode");
    }
    Ok(())
}

impl<'a> Provenance<'a> {
    fn validate_source(
        &mut self,
        value: &Value,
        candidate: &JsonDocument,
    ) -> Result<(), McpResultError> {
        let source = closed(
            value,
            &["origin", "method"],
            &["content_block_index", "byte_start", "byte_end"],
        )?;
        let origin = get(source, "origin").and_then(text)?;
        let method = get(source, "method").and_then(text)?;
        match (origin, method, source.len()) {
            ("structured_content", "structured_content", 2) => {
                if self.protocol.get("structuredContent") != Some(candidate.value()) {
                    return shape("structured candidate value");
                }
                Ok(())
            },
            ("text", "whole_block" | "fence" | "embedded", 5) => self.check_span(source, candidate),
            _ => shape("candidate source"),
        }
    }

    fn check_span(&mut self, source: &Map, candidate: &JsonDocument) -> Result<(), McpResultError> {
        let original = self.block_text(source)?;
        let start = get(source, "byte_start").and_then(index_value)?;
        let end = get(source, "byte_end").and_then(index_value)?;
        let span = original
            .get(start..end)
            .ok_or(McpResultError::Shape("UTF-8 source span"))?;
        self.inspected = self
            .inspected
            .checked_add(span.len())
            .ok_or(McpResultError::Limit("source validation work"))?;
        if self.inspected > self.limits.max_document_bytes.saturating_mul(4) {
            return Err(McpResultError::Limit("source validation work"));
        }
        if JsonDocument::new(span.as_bytes(), self.limits)?.as_bytes() != candidate.as_bytes() {
            return shape("text candidate value");
        }
        Ok(())
    }

    fn block_text(&self, source: &Map) -> Result<&'a str, McpResultError> {
        let index = index_value(get(source, "content_block_index")?)?;
        let Some(Value::Map(block)) = self.blocks.get(index) else {
            return shape("source content block");
        };
        if !matches!(block.get("type"), Some(Value::Text(kind)) if kind == "text") {
            return shape("source content kind");
        }
        text(get(block, "text")?)
    }
}

fn array(value: &Value) -> Result<&[Value], McpResultError> {
    match value {
        Value::Array(values) => Ok(values),
        _ => Err(McpResultError::Shape("array")),
    }
}

fn index_value(value: &Value) -> Result<usize, McpResultError> {
    match value {
        Value::Integer(value) => {
            usize::try_from(*value).map_err(|_| McpResultError::Shape("nonnegative index"))
        },
        _ => Err(McpResultError::Shape("nonnegative index")),
    }
}

fn shape<T>(site: &'static str) -> Result<T, McpResultError> {
    Err(McpResultError::Shape(site))
}

#[test]
fn absent_tool_data_distinguishes_no_candidate_from_extraction_exhaustion() {
    let limits = Limits::default();
    let admit = |extraction: &str| {
        let raw = format!(
            r#"{{
            "protocol_result":{{"content":[]}},
            "extraction":{{"candidates":[],{extraction}}},
            "validation":{{
                "declared_schema":{{"status":"not_configured"}},
                "inferred_schema":{{"status":"not_configured"}},
                "application_schema":{{"status":"not_configured"}}
            }}
        }}"#
        );
        let document = JsonDocument::new(raw.as_bytes(), &limits).unwrap();
        McpToolResult::from_value(document.value(), &limits)
    };
    for fields in [
        r#""status":"none""#,
        r#""status":"exhausted","exhausted_limit":"work""#,
    ] {
        let result = admit(fields).unwrap();
        let bytes = result.encode(&limits).unwrap();
        assert_eq!(McpToolResult::decode(&bytes, &limits).unwrap(), result);
    }
    for fields in [
        r#""status":"none","exhausted_limit":"work""#,
        r#""status":"exhausted""#,
        r#""status":"exhausted","exhausted_limit":"unknown""#,
        r#""status":"ambiguous""#,
        r#""status":"selected""#,
    ] {
        assert!(admit(fields).is_err(), "{fields}");
    }
}
