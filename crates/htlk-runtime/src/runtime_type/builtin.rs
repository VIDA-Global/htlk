use super::*;

// Keep protocol/regex temporaries out of recursive collection validation frames.
pub(super) fn matches_builtin(
    value: &Value,
    p: P,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
    depth: usize,
) -> Result<bool, Error> {
    match p {
        P::String => Ok(matches!(value, Value::Text(_))),
        P::Integer => Ok(matches!(value, Value::Integer(_))),
        P::Float => Ok(matches!(value, Value::Float(_))),
        P::Boolean => Ok(matches!(value, Value::Bool(_))),
        P::Null => Ok(matches!(value, Value::Null)),
        P::Bytes => Ok(matches!(value, Value::Bytes(_))),
        P::Json => Ok(json_value(value, meter)?.is_some()),
        _ => structured(value, p, schemas, meter, depth),
    }
}

fn structured(
    value: &Value,
    p: P,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
    depth: usize,
) -> Result<bool, Error> {
    match p {
        P::McpToolResult => tool(value, meter),
        P::Regex => regex(value, meter),
        P::McpResourceResult => resource(value, meter),
        P::McpPromptResult => prompt(value, meter),
        P::Error => {
            let shape = crate::builtin_record_type(p, meter.program_limits())?
                .ok_or(Error::UnresolvedType)?;
            matches_type(value, &shape, schemas, meter, depth + 1)
        },
        _ => Err(Error::UnresolvedType),
    }
}

fn tool(value: &Value, meter: &mut EvaluationMeter<'_>) -> Result<bool, Error> {
    let Some(json) = json_value(value, meter)? else {
        return Ok(false);
    };
    meter.charge((json.as_bytes().len() as u64).saturating_mul(5))?;
    match htlk_executable::McpToolResult::from_value(json.value(), meter.program_limits()) {
        Ok(result) => tool_protocol(result.value(), meter),
        Err(error) => tool_error(error),
    }
}

fn tool_error(error: htlk_executable::McpResultError) -> Result<bool, Error> {
    use htlk_executable::McpResultError as E;
    match error {
        E::Codec(error) | E::Json(JsonError::Codec(error)) => Err(error.into()),
        E::Limit(resource) => Err(Error::Limit(resource)),
        E::Json(JsonError::AllocationFailed) => Err(Error::AllocationFailed),
        E::Json(JsonError::LimitExceeded { .. }) => Err(Error::Limit("MCP tool result")),
        _ => Ok(false),
    }
}

fn tool_protocol(value: &Value, meter: &mut EvaluationMeter<'_>) -> Result<bool, Error> {
    let Value::Map(result) = value else {
        return Ok(false);
    };
    let Some(protocol) = result.get("protocol_result") else {
        return Ok(false);
    };
    let Some(protocol) = json_value(protocol, meter)? else {
        return Ok(false);
    };
    validate_tool(&protocol, meter)
}

fn validate_tool(protocol: &JsonDocument, meter: &EvaluationMeter<'_>) -> Result<bool, Error> {
    match crate::validate_mcp_tool_result(protocol, meter.program_limits()) {
        Ok(()) => Ok(true),
        Err(McpValidationError::ToolResult | McpValidationError::BinaryEncoding) => Ok(false),
        Err(McpValidationError::BinaryLimit) => Err(Error::Limit("binary bytes")),
        Err(McpValidationError::Native(error)) => Err(error.into()),
        Err(McpValidationError::Codec(error)) => Err(error.into()),
        Err(_) => Err(Error::OperandType),
    }
}

fn regex(value: &Value, meter: &mut EvaluationMeter<'_>) -> Result<bool, Error> {
    let Value::Map(m) = value else {
        return Ok(false);
    };
    let (Some(Value::Text(pattern)), Some(Value::Text(flags))) = (m.get("pattern"), m.get("flags"))
    else {
        return Ok(false);
    };
    if m.len() != 2 {
        return Ok(false);
    }
    match crate::evaluate::compile_regex(pattern, flags, meter) {
        Ok(()) => Ok(true),
        Err(Error::Regex) => Ok(false),
        Err(e) => Err(e),
    }
}

fn resource(value: &Value, meter: &mut EvaluationMeter<'_>) -> Result<bool, Error> {
    inspect_collections(value, meter)?;
    match crate::mcp::protocol::snapshot_shape(value, meter.codec_limits()) {
        Ok(_) => Ok(true),
        Err(McpValidationError::SnapshotShape | McpValidationError::SnapshotIdentity) => Ok(false),
        Err(McpValidationError::Codec(e)) => Err(e.into()),
        _ => Err(Error::OperandType),
    }
}

fn prompt(value: &Value, meter: &mut EvaluationMeter<'_>) -> Result<bool, Error> {
    let Some(json) = json_value(value, meter)? else {
        return Ok(false);
    };
    match crate::validate_mcp_prompt_result(&json, meter.program_limits()) {
        Ok(()) => Ok(true),
        Err(McpValidationError::PromptResult | McpValidationError::BinaryEncoding) => Ok(false),
        Err(McpValidationError::BinaryLimit) => Err(Error::Limit("binary bytes")),
        Err(McpValidationError::Native(e)) => Err(e.into()),
        Err(McpValidationError::Codec(e)) => Err(e.into()),
        _ => Err(Error::OperandType),
    }
}
