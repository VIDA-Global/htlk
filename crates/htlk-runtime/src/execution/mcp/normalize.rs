//! Validate prompt and resource replies, authorizing each returned URI.
use super::*;

pub(super) async fn normalize(
    runtime: &Runtime,
    scope: &ScopeState,
    binding: &McpBinding,
    raw: &[u8],
    attempt: &Value,
) -> Result<Value, RuntimeError> {
    let document = JsonDocument::new(raw, &runtime.config.limits)
        .map_err(|_| RuntimeError::failure(FailureCode::McpProtocol))?;
    match binding.kind() {
        McpBindingKind::Tool { .. } => Err(err()),
        McpBindingKind::Prompt { .. } => {
            crate::validate_mcp_prompt_result(&document, &runtime.config.limits)
                .map_err(|_| RuntimeError::failure(FailureCode::McpProtocol))?;
            Ok(document.value().clone())
        },
        _ => resources(runtime, scope, binding, &document, attempt),
    }
}

fn resources(
    runtime: &Runtime,
    scope: &ScopeState,
    binding: &McpBinding,
    document: &JsonDocument,
    attempt: &Value,
) -> Result<Value, RuntimeError> {
    validate(runtime, document)?;
    let Value::Array(contents) = field(document.value(), "contents")? else {
        return Err(err());
    };
    let mut result = Vec::new();
    let requested_uri = string(attempt, "requested_uri")?;
    for content in contents {
        let uri = string(content, "uri")?;
        runtime.policy.authorize(
            &scope.context,
            Authorization::ReadResource {
                binding,
                requested_uri: &requested_uri,
                uri: &uri,
            },
        )?;
        result.push(item(runtime, uri, content)?);
    }
    snapshot(runtime, binding, attempt, result)
}

fn validate(runtime: &Runtime, document: &JsonDocument) -> Result<(), RuntimeError> {
    if !htlk_analyzer::mcp_schema_validators()
        .map_err(RuntimeError::invariant)?
        .validate(
            &format!("{}:ReadResourceResult", htlk_analyzer::MCP_SCHEMA_URI),
            document,
            &runtime.config.limits,
        )
        .map_err(RuntimeError::invariant)?
    {
        return Err(RuntimeError::failure(FailureCode::McpProtocol));
    }
    Ok(())
}

fn item(runtime: &Runtime, uri: String, content: &Value) -> Result<Value, RuntimeError> {
    let mut fields = vec![("uri".into(), Value::Text(uri))];
    if let Some(mime) = map(content)?.get("mimeType") {
        fields.push(("mime_type".into(), mime.clone()));
    }
    if let Some(value) = map(content)?.get("text") {
        fields.push(("kind".into(), Value::Text("text".into())));
        fields.push(("text".into(), value.clone()));
    } else {
        let bytes = decode(runtime, content)?;
        fields.push(("kind".into(), Value::Text("bytes".into())));
        fields.push(("data".into(), Value::Bytes(bytes)));
    }
    Ok(Value::Map(Map::try_from_entries(fields)?))
}

fn decode(runtime: &Runtime, content: &Value) -> Result<Vec<u8>, RuntimeError> {
    use base64::Engine as _;
    let blob = string(content, "blob")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(blob)
        .map_err(|_| RuntimeError::failure(FailureCode::McpProtocol))?;
    if bytes.len() > runtime.config.limits.max_document_bytes {
        return Err(RuntimeError::failure(FailureCode::McpProtocol));
    }
    Ok(bytes)
}

fn snapshot(
    runtime: &Runtime,
    binding: &McpBinding,
    attempt: &Value,
    result: Vec<Value>,
) -> Result<Value, RuntimeError> {
    let result = object([
        (
            "server_identity",
            Value::Text(
                binding
                    .server()
                    .digest(&runtime.config.limits)
                    .map_err(RuntimeError::invariant)?
                    .to_string(),
            ),
        ),
        (
            "descriptor_digest",
            Value::Text(binding.descriptor().to_string()),
        ),
        ("requested_uri", field(attempt, "requested_uri")?.clone()),
        ("contents", Value::Array(result)),
    ])?;
    crate::validate_resource_snapshot(
        &result,
        binding,
        &string(attempt, "requested_uri")?,
        &runtime.config.limits,
    )
    .map_err(|_| RuntimeError::failure(FailureCode::McpProtocol))?;
    Ok(result)
}
