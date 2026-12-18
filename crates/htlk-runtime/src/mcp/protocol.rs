//! Actual-value checking of pinned MCP results and normalized resource snapshots.
#[cfg(test)]
mod tests;
use htlk_analyzer::{MCP_SCHEMA_URI, McpValidationError, mcp_schema_validators};
use htlk_executable::{
    JsonDocument, McpBinding, McpBindingKind,
    cbor::{self, Limits, Map, Value},
    digest::Digest,
};

/// Validates every pinned tool-result content alternative, with or without a schema.
/// This does not assess `outputSchema`, extract JSON, or turn `isError` into success.
///
/// # Errors
/// Returns malformed protocol shapes, invalid base64, or resource/engine failures.
pub fn validate_mcp_tool_result(
    document: &JsonDocument,
    limits: &Limits,
) -> Result<(), McpValidationError> {
    tool_blocks(document, limits).map(|_| ())
}

pub(super) struct ResultBlocks<'a> {
    pub root: &'a Map,
    pub items: &'a [Value],
}

pub(super) fn tool_blocks<'a>(
    document: &'a JsonDocument,
    limits: &Limits,
) -> Result<ResultBlocks<'a>, McpValidationError> {
    validate_blocks(document, limits, ResultKind::Tool)
}

/// Validates protocol prompt results, including base64 content under value limits.
///
/// # Errors
/// Returns malformed protocol data, invalid base64 or resource failures.
pub fn validate_mcp_prompt_result(
    document: &JsonDocument,
    limits: &Limits,
) -> Result<(), McpValidationError> {
    validate_blocks(document, limits, ResultKind::Prompt).map(|_| ())
}

#[derive(Clone, Copy)]
enum ResultKind {
    Tool,
    Prompt,
}

fn validate_blocks<'a>(
    document: &'a JsonDocument,
    limits: &Limits,
    kind: ResultKind,
) -> Result<ResultBlocks<'a>, McpValidationError> {
    let (schema, collection, malformed) = match kind {
        ResultKind::Tool => ("CallToolResult", "content", McpValidationError::ToolResult),
        ResultKind::Prompt => (
            "GetPromptResult",
            "messages",
            McpValidationError::PromptResult,
        ),
    };
    if !mcp_schema_validators()?.validate(
        &format!("{MCP_SCHEMA_URI}:{schema}"),
        document,
        limits,
    )? {
        return Err(malformed);
    }
    let root = super::as_map(document.value()).map_err(|_| malformed.clone())?;
    let Some(Value::Array(items)) = root.get(collection) else {
        return Err(malformed);
    };
    for item in items {
        let content = block_content(item, kind).map_err(|_| malformed.clone())?;
        content_binary(content, limits)?;
    }
    Ok(ResultBlocks { root, items })
}

fn block_content(item: &Value, kind: ResultKind) -> Result<&Map, super::RuntimeFailure> {
    let entry = super::as_map(item)?;
    match kind {
        ResultKind::Prompt => super::get(entry, "content").and_then(super::as_map),
        ResultKind::Tool => Ok(entry),
    }
}

pub(crate) fn content_binary(content: &Map, limits: &Limits) -> Result<(), McpValidationError> {
    match content.get("type") {
        Some(Value::Text(kind)) if kind == "image" || kind == "audio" => {
            if let Some(Value::Text(data)) = content.get("data") {
                base64_data(data, limits)?;
            }
        },
        Some(Value::Text(kind)) if kind == "resource" => {
            if let Some(Value::Map(resource)) = content.get("resource")
                && let Some(Value::Text(data)) = resource.get("blob")
            {
                base64_data(data, limits)?;
            }
        },
        _ => (),
    }
    Ok(())
}

fn base64_data(data: &str, limits: &Limits) -> Result<(), McpValidationError> {
    use std::io::Read;
    let mut decoder = base64::read::DecoderReader::new(
        data.as_bytes(),
        &base64::engine::general_purpose::STANDARD,
    );
    let mut buffer = [0u8; 1024];
    let mut total = 0usize;
    loop {
        let n = decoder
            .read(&mut buffer)
            .map_err(|_| McpValidationError::BinaryEncoding)?;
        if n == 0 {
            return Ok(());
        }
        total = total
            .checked_add(n)
            .ok_or(McpValidationError::BinaryLimit)?;
        if total > limits.max_document_bytes {
            return Err(McpValidationError::BinaryLimit);
        }
    }
}

/// Checks a normalized McpResourceResult against its frozen binding and URI.
/// This built-in type has the canonical wire name `McpResourceResult`.
///
/// # Errors
/// Returns invalid shape/content, identity mismatch or resource failures.
pub fn validate_resource_snapshot(
    value: &Value,
    binding: &McpBinding,
    requested_uri: &str,
    limits: &Limits,
) -> Result<(), McpValidationError> {
    check_request(binding, requested_uri)?;
    let m = snapshot_shape(value, limits)?;
    if digest(m.get("server_identity"))? != binding.server().digest(limits)?
        || digest(m.get("descriptor_digest"))? != binding.descriptor()
        || text(m.get("requested_uri"))? != requested_uri
    {
        return Err(McpValidationError::SnapshotIdentity);
    }
    Ok(())
}

fn check_request(binding: &McpBinding, requested_uri: &str) -> Result<(), McpValidationError> {
    match binding.kind() {
        McpBindingKind::Resource { uri } if uri == requested_uri => (),
        McpBindingKind::Template { .. } => (),
        _ => return Err(McpValidationError::SnapshotIdentity),
    }
    Ok(())
}

pub(crate) fn snapshot_shape<'a>(
    value: &'a Value,
    limits: &Limits,
) -> Result<&'a Map, McpValidationError> {
    cbor::encode(value, limits)?;
    let m = closed(
        value,
        &[
            "server_identity",
            "requested_uri",
            "descriptor_digest",
            "contents",
        ],
        &[],
    )?;
    digest(m.get("server_identity"))?;
    digest(m.get("descriptor_digest"))?;
    text(m.get("requested_uri"))?;
    let Some(Value::Array(contents)) = m.get("contents") else {
        return Err(McpValidationError::SnapshotShape);
    };
    for content in contents {
        snapshot_item(content)?;
    }
    Ok(m)
}

fn snapshot_item(content: &Value) -> Result<(), McpValidationError> {
    let Value::Map(m) = content else {
        return Err(McpValidationError::SnapshotShape);
    };
    let key = match text(m.get("kind"))? {
        "text" => "text",
        "bytes" => "data",
        _ => return Err(McpValidationError::SnapshotShape),
    };
    let m = closed(content, &["kind", "uri", key], &["mime_type"])?;
    text(m.get("uri"))?;
    m.get("mime_type").map(|v| text(Some(v))).transpose()?;
    match (key, m.get(key)) {
        ("text", Some(Value::Text(_))) | ("data", Some(Value::Bytes(_))) => (),
        _ => return Err(McpValidationError::SnapshotShape),
    }
    Ok(())
}

fn closed<'a>(
    v: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map, McpValidationError> {
    let Value::Map(m) = v else {
        return Err(McpValidationError::SnapshotShape);
    };
    if required.iter().any(|k| m.get(k).is_none())
        || m.iter()
            .any(|(k, _)| !required.contains(&k) && !optional.contains(&k))
    {
        return Err(McpValidationError::SnapshotShape);
    }
    Ok(m)
}

fn text(v: Option<&Value>) -> Result<&str, McpValidationError> {
    if let Some(Value::Text(v)) = v {
        Ok(v)
    } else {
        Err(McpValidationError::SnapshotShape)
    }
}

fn digest(v: Option<&Value>) -> Result<Digest, McpValidationError> {
    text(v)?
        .parse()
        .map_err(|_| McpValidationError::SnapshotIdentity)
}
