//! Canonical normalization decisions with bounded candidate diagnostics.
use super::*;

pub(in crate::execution::mcp) struct Observation<'a> {
    pub identity: (InvocationId, AttemptId),
    pub binding: &'a McpBinding,
    pub raw_digest: Digest,
    pub delivery: McpDelivery,
}

struct Assessment {
    failure: Option<FailureCode>,
    processing: bool,
    envelope: Value,
    extraction: Value,
    selected: Value,
    exhausted: Value,
    count: Value,
    validation: Value,
    detail: Value,
    truncated: bool,
}

impl Assessment {
    fn normalized(
        result: &NormalizedToolResult,
        binding: &McpBinding,
        limits: &Limits,
    ) -> Result<Self, RuntimeError> {
        let envelope = map(result.envelope().value())?;
        let extraction = map(field(result.envelope().value(), "extraction")?)?;
        let (detail, truncated) = details(
            result,
            binding
                .result_policy()
                .ok_or_else(err)?
                .extraction
                .limits
                .diagnostic_bytes,
            limits,
        )?;
        Ok(Self {
            failure: result.failure().map(|failure| failure.code()),
            processing: false,
            envelope: Value::Text(result.envelope().document().digest().to_string()),
            extraction: extraction.get("status").ok_or_else(err)?.clone(),
            selected: extraction
                .get("selected_candidate_id")
                .cloned()
                .unwrap_or(Value::Null),
            exhausted: extraction
                .get("exhausted_limit")
                .cloned()
                .unwrap_or(Value::Null),
            count: integer(result.extraction().candidates().len())?,
            validation: envelope.get("validation").ok_or_else(err)?.clone(),
            detail,
            truncated,
        })
    }

    fn failed(error: &ToolNormalizationError) -> Self {
        Self {
            failure: Some(error.code()),
            processing: true,
            envelope: Value::Null,
            extraction: Value::Null,
            selected: Value::Null,
            exhausted: Value::Null,
            count: Value::Integer(0),
            validation: Value::Null,
            detail: Value::Array(vec![]),
            truncated: false,
        }
    }

    fn encode(self, observation: &Observation<'_>, limits: &Limits) -> Result<Value, RuntimeError> {
        let Observation {
            binding,
            raw_digest,
            delivery,
            ..
        } = *observation;
        let Self {
            failure,
            processing,
            envelope,
            extraction,
            selected,
            exhausted,
            count,
            validation,
            detail,
            truncated,
        } = self;
        let normalization = object([
            (
                "binding_digest",
                Value::Text(
                    binding
                        .digest(limits)
                        .map_err(RuntimeError::invariant)?
                        .to_string(),
                ),
            ),
            ("raw_digest", Value::Text(raw_digest.to_string())),
            (
                "failure_code",
                failure.map_or(Value::Null, |code| Value::Text(code.to_string())),
            ),
            ("processing_failure", Value::Bool(processing)),
            ("envelope_digest", envelope),
            ("extraction_status", extraction),
            ("selected_candidate_id", selected),
            ("exhausted_limit", exhausted),
            ("candidate_count", count),
            ("validation", validation),
            ("detail", detail),
            ("detail_truncated", Value::Bool(truncated)),
            (
                "response_received",
                Value::Bool(delivery == McpDelivery::ResponseReceived),
            ),
            (
                "effect_outcome_uncertain",
                Value::Bool(
                    delivery == McpDelivery::PossiblySent
                        || (failure.is_some() && delivery == McpDelivery::ResponseReceived),
                ),
            ),
        ])?;
        Ok(normalization)
    }
}

impl Observation<'_> {
    pub(in crate::execution::mcp) fn saved_failure(
        &self,
        saved: Option<&StoredRecord>,
        limits: &Limits,
    ) -> Result<Option<FailureCode>, RuntimeError> {
        let Some(saved) = saved else {
            return Ok(None);
        };
        validate_record(
            saved,
            self.identity.0,
            self.identity.1,
            self.binding,
            self.raw_digest,
            limits,
        )
    }

    pub(in crate::execution::mcp) fn record_value(
        &self,
        result: Result<&NormalizedToolResult, &ToolNormalizationError>,
        protection: &SecurityLabels,
        limits: &Limits,
    ) -> Result<Value, RuntimeError> {
        let Self {
            identity: (invocation, attempt),
            binding,
            ..
        } = *self;
        let assessment = match result {
            Ok(result) => Assessment::normalized(result, binding, limits)?,
            Err(error) => Assessment::failed(error),
        };
        let failure = assessment.failure;
        let normalization = assessment.encode(self, limits)?;
        let normalization_digest = hash_bytes(&cbor::encode(&normalization, limits)?);
        object([
            ("category", Value::Text("mcp_normalization".into())),
            ("invocation_id", Value::Text(invocation.to_string())),
            ("attempt_id", Value::Text(attempt.to_string())),
            (
                "canonical_path",
                Value::Text(format!(
                    "/bindings/{}",
                    binding.digest(limits).map_err(RuntimeError::invariant)?
                )),
            ),
            (
                "failure_code",
                failure.map_or(Value::Null, |code| Value::Text(code.to_string())),
            ),
            (
                "normalization_digest",
                Value::Text(normalization_digest.to_string()),
            ),
            ("normalization", normalization),
            ("influence_labels", protection.to_value(limits)?),
        ])
    }
}

pub(in crate::execution::mcp) fn validate_record(
    record: &StoredRecord,
    invocation: InvocationId,
    attempt: AttemptId,
    binding: &McpBinding,
    raw: Digest,
    limits: &Limits,
) -> Result<Option<FailureCode>, RuntimeError> {
    identity(record, invocation, attempt)?;
    let normalization = field(&record.payload, "normalization")?;
    integrity(record, normalization, raw, limits)?;
    binding_identity(record, normalization, binding, limits)?;
    processing_failure(normalization)
}

fn processing_failure(normalization: &Value) -> Result<Option<FailureCode>, RuntimeError> {
    match field(normalization, "processing_failure")? {
        Value::Bool(false) => Ok(None),
        Value::Bool(true) => Ok(Some(
            string(normalization, "failure_code")?
                .parse()
                .map_err(RuntimeError::invariant)?,
        )),
        _ => Err(err()),
    }
}

fn identity(
    record: &StoredRecord,
    invocation: InvocationId,
    attempt: AttemptId,
) -> Result<(), RuntimeError> {
    if !record.final_record
        || record.key.id != record_id(&attempt.to_string())
        || string(&record.payload, "category")? != "mcp_normalization"
        || string(&record.payload, "invocation_id")? != invocation.to_string()
        || string(&record.payload, "attempt_id")? != attempt.to_string()
    {
        return Err(RuntimeError::failure(FailureCode::Digest));
    }
    Ok(())
}

fn integrity(
    record: &StoredRecord,
    normalization: &Value,
    raw: Digest,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    if digest(&record.payload, "normalization_digest")?
        != hash_bytes(&cbor::encode(normalization, limits)?)
        || digest(normalization, "raw_digest")? != raw
    {
        return Err(RuntimeError::failure(FailureCode::Digest));
    }
    Ok(())
}

fn binding_identity(
    record: &StoredRecord,
    normalization: &Value,
    binding: &McpBinding,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let expected = binding.digest(limits).map_err(RuntimeError::invariant)?;
    if digest(normalization, "binding_digest")? != expected
        || field(&record.payload, "failure_code")? != field(normalization, "failure_code")?
        || string(&record.payload, "canonical_path")? != format!("/bindings/{}", expected)
    {
        return Err(RuntimeError::failure(FailureCode::Digest));
    }
    Ok(())
}

fn details(
    result: &NormalizedToolResult,
    maximum: usize,
    limits: &Limits,
) -> Result<(Value, bool), RuntimeError> {
    let mut remaining = maximum.saturating_sub(1);
    let mut output = Vec::new();
    let truncated = candidates(result, &mut remaining, &mut output, limits)?
        || diagnostics(result, remaining, &mut output)?;
    let value = Value::Array(output);
    let effective = Limits {
        max_document_bytes: maximum.min(limits.max_document_bytes),
        max_depth: limits.max_depth,
    };
    cbor::encode(&value, &effective)?;
    Ok((value, truncated))
}

fn candidates(
    result: &NormalizedToolResult,
    remaining: &mut usize,
    output: &mut Vec<Value>,
    limits: &Limits,
) -> Result<bool, RuntimeError> {
    for (index, candidate) in result.extraction().candidates().iter().enumerate() {
        if *remaining < 512 {
            return Ok(true);
        }
        *remaining -= 512;
        let (sources, truncated) = sources(candidate.sources(), remaining, limits)?;
        output.try_reserve(1).map_err(RuntimeError::invariant)?;
        output.push(object([
            ("kind", Value::Text("candidate".into())),
            ("id", Value::Text(format!("candidate_{index}"))),
            (
                "value_digest",
                Value::Text(candidate.document().digest().to_string()),
            ),
            ("source_count", integer(candidate.sources().len())?),
            ("sources", Value::Array(sources)),
        ])?);
        if truncated {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sources(
    input: &[crate::ExtractionSource],
    remaining: &mut usize,
    limits: &Limits,
) -> Result<(Vec<Value>, bool), RuntimeError> {
    let mut truncated = false;
    let mut sources = Vec::new();
    for source in input {
        if *remaining < 256 {
            truncated = true;
            break;
        }
        let source = source_value(*source)?;
        let bytes = cbor::encode(&source, limits)?.len().saturating_add(9);
        if bytes > *remaining {
            truncated = true;
            break;
        }
        *remaining -= bytes;
        sources.try_reserve(1).map_err(RuntimeError::invariant)?;
        sources.push(source);
    }
    Ok((sources, truncated))
}

fn diagnostics(
    result: &NormalizedToolResult,
    mut remaining: usize,
    output: &mut Vec<Value>,
) -> Result<bool, RuntimeError> {
    for diagnostic in result.extraction().diagnostics() {
        if remaining < 256 {
            return Ok(true);
        }
        remaining -= 256;
        output.try_reserve(1).map_err(RuntimeError::invariant)?;
        output.push(object([
            ("kind", Value::Text("parse".into())),
            ("category", Value::Text(diagnostic.category.into())),
            (
                "content_block_index",
                Value::Integer(i64::from(diagnostic.block)),
            ),
            ("byte_start", integer(diagnostic.start)?),
            ("byte_end", integer(diagnostic.end)?),
        ])?);
    }
    Ok(false)
}

fn source_value(source: crate::ExtractionSource) -> Result<Value, RuntimeError> {
    Ok(match source {
        crate::ExtractionSource::StructuredContent => object([
            ("origin", Value::Text("structured_content".into())),
            ("method", Value::Text("structured_content".into())),
        ])?,
        crate::ExtractionSource::Text {
            block,
            start,
            end,
            method,
        } => object([
            ("origin", Value::Text("text".into())),
            (
                "method",
                Value::Text(
                    match method {
                        crate::TextExtractionMethod::WholeBlock => "whole_block",
                        crate::TextExtractionMethod::Fence => "fence",
                        crate::TextExtractionMethod::Embedded => "embedded",
                    }
                    .into(),
                ),
            ),
            ("content_block_index", Value::Integer(i64::from(block))),
            ("byte_start", integer(start)?),
            ("byte_end", integer(end)?),
        ])?,
    })
}

fn integer(value: usize) -> Result<Value, RuntimeError> {
    Ok(Value::Integer(
        i64::try_from(value).map_err(RuntimeError::invariant)?,
    ))
}
