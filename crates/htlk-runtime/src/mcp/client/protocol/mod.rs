//! Pure client-service admission, including semantic constraints not expressed by
//! the generated MCP JSON Schema. No schema or URL is fetched during validation.
mod sampling;
#[cfg(test)]
mod tests;
use super::*;
use crate::mcp::{as_map, as_text, get};
use htlk_analyzer::{
    McpMessageKind, NativeSchemaOptions, NativeSchemas, SchemaCatalog, validate_mcp_message,
};
pub(super) use sampling::sampling_service;
use sampling::{sampling_request, sampling_result};
use std::collections::BTreeSet;

/// A validated incoming client-service category. Capability gates are checked
/// separately from shape and cross-message semantic validity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpIncomingKind {
    /// Model generation, optionally using tools or host-provided context.
    Sampling,
    /// Schema-driven in-band form interaction.
    Form,
    /// Out-of-band URL interaction.
    Url,
    /// Host roots inquiry.
    Roots,
}

/// Redacted validation disposition suitable for a JSON-RPC error response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpClientValidationError {
    /// The method is not implemented or its base service is not installed.
    UnsupportedMethod,
    /// An extension/mode was not advertised, or request parameters are invalid.
    InvalidRequest,
    /// The host returned an invalid response or violated request-specific rules.
    InvalidResponse,
}

impl McpClientValidationError {
    /// Standard JSON-RPC error code; messages never contain raw request/result data.
    pub fn rpc_code(self) -> i64 {
        match self {
            Self::UnsupportedMethod => -32601,
            Self::InvalidRequest => -32602,
            Self::InvalidResponse => -32603,
        }
    }
}

impl fmt::Display for McpClientValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedMethod => "Unsupported client service.",
            Self::InvalidRequest => "Invalid client-service parameters.",
            Self::InvalidResponse => "Invalid host-service result.",
        })
    }
}

impl std::error::Error for McpClientValidationError {}

/// Independently checks a complete incoming request and installed capabilities.
/// Validation never dispatches handlers, reads roots, or acquires context/URLs.
///
/// # Errors
/// Returns unsupported service or invalid request/capability use.
pub fn validate_client_request(
    request: &JsonDocument,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<McpIncomingKind, McpClientValidationError> {
    // Task augmentation is validated by the installed durable receiver. It must
    // be ignored for otherwise supported methods when that service is absent.
    let underlying = mcp_without_task_augmentation(request, limits)
        .map_err(|_| McpClientValidationError::InvalidRequest)?;
    let request = &underlying;
    let invalid = McpClientValidationError::InvalidRequest;
    let fields = as_map(request.value()).map_err(|_| invalid)?;
    let kind = classify(fields, config)?;
    let shape = match kind {
        McpIncomingKind::Sampling => McpMessageKind::SamplingRequest,
        McpIncomingKind::Form | McpIncomingKind::Url => McpMessageKind::ElicitationRequest,
        McpIncomingKind::Roots => McpMessageKind::RootsRequest,
    };
    validate_mcp_message(shape, request, limits).map_err(|_| invalid)?;
    let params = fields
        .get("params")
        .map(as_map)
        .transpose()
        .map_err(|_| invalid)?;
    admit(kind, params, config, limits)?;
    Ok(kind)
}

fn classify(
    fields: &Map,
    config: &McpClientConfig,
) -> Result<McpIncomingKind, McpClientValidationError> {
    let method = fields
        .get("method")
        .and_then(|v| as_text(v).ok())
        .ok_or(McpClientValidationError::InvalidRequest)?;
    let installed = |service| config.handler(service).is_some();
    let kind = match method {
        "sampling/createMessage" if installed(McpClientService::Sampling) => {
            McpIncomingKind::Sampling
        },
        "elicitation/create"
            if installed(McpClientService::ElicitationForm)
                || installed(McpClientService::ElicitationUrl) =>
        {
            elicitation(fields)?
        },
        "roots/list" if installed(McpClientService::Roots) => McpIncomingKind::Roots,
        _ => return Err(McpClientValidationError::UnsupportedMethod),
    };
    Ok(kind)
}

fn elicitation(fields: &Map) -> Result<McpIncomingKind, McpClientValidationError> {
    let invalid = McpClientValidationError::InvalidRequest;
    Ok(
        match fields
            .get("params")
            .and_then(|v| as_map(v).ok())
            .and_then(|p| p.get("mode"))
        {
            None => McpIncomingKind::Form,
            Some(Value::Text(mode)) if mode == "form" => McpIncomingKind::Form,
            Some(Value::Text(mode)) if mode == "url" => McpIncomingKind::Url,
            _ => return Err(invalid),
        },
    )
}

fn admit(
    kind: McpIncomingKind,
    params: Option<&Map>,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<(), McpClientValidationError> {
    let invalid = McpClientValidationError::InvalidRequest;
    match kind {
        McpIncomingKind::Sampling => {
            sampling_request(params.ok_or(invalid)?, config, limits).map_err(|_| invalid)?
        },
        McpIncomingKind::Roots => (),
        _ => admit_elicitation(kind, params, config, limits)?,
    }
    Ok(())
}

fn admit_elicitation(
    kind: McpIncomingKind,
    params: Option<&Map>,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<(), McpClientValidationError> {
    let invalid = McpClientValidationError::InvalidRequest;
    let installed = |service| config.handler(service).is_some();
    if kind == McpIncomingKind::Form {
        if !installed(McpClientService::ElicitationForm) {
            return Err(invalid);
        }
        prepare_schema(
            params
                .ok_or(invalid)?
                .get("requestedSchema")
                .ok_or(invalid)?,
            limits,
        )
        .map_err(|_| invalid)?;
    } else {
        if !installed(McpClientService::ElicitationUrl) {
            return Err(invalid);
        }
        let params = params.ok_or(invalid)?;
        let url = params
            .get("url")
            .and_then(|v| as_text(v).ok())
            .ok_or(invalid)?;
        // Syntax validity is distinct from host consent/navigation policy.
        // Parsing never fetches the URL or invokes a scheme handler.
        reqwest::Url::parse(url).map_err(|_| invalid)?;
    }
    Ok(())
}

/// Checks an outgoing host result against the admitted request and negotiated
/// service. Protocol success does not imply runtime acceptance or delivery.
///
/// # Errors
/// Returns invalid request or result shape, schema, modality, or tool-message rules.
pub fn validate_client_result(
    request: &JsonDocument,
    result: &JsonDocument,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<(), McpClientValidationError> {
    let kind = validate_client_request(request, config, limits)?;
    check_result(kind, request, result, config, limits)
        .map_err(|_| McpClientValidationError::InvalidResponse)
}

fn check_result(
    kind: McpIncomingKind,
    request: &JsonDocument,
    result: &JsonDocument,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<(), RuntimeFailure> {
    let request = as_map(request.value())?;
    match kind {
        McpIncomingKind::Sampling => check_sampling(request, result, config, limits),
        McpIncomingKind::Form | McpIncomingKind::Url => elicitation_result(
            as_map(get(request, "params")?)?,
            as_map(result.value())?,
            kind,
            limits,
        ),
        McpIncomingKind::Roots => roots(result, limits),
    }
}

fn check_sampling(
    request: &Map,
    result: &JsonDocument,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<(), RuntimeFailure> {
    validate_mcp_message(McpMessageKind::SamplingResult, result, limits)
        .map_err(FailureCode::McpProtocol.redact())?;
    sampling_result(
        as_map(get(request, "params")?)?,
        as_map(result.value())?,
        config,
        limits,
    )
}

fn roots(result: &JsonDocument, limits: &Limits) -> Result<(), RuntimeFailure> {
    validate_mcp_message(McpMessageKind::RootsResult, result, limits)
        .map_err(FailureCode::McpProtocol.redact())?;
    let Value::Array(roots) = get(as_map(result.value())?, "roots")? else {
        return Err(fail(FailureCode::McpProtocol));
    };
    for root in roots {
        check_root(root)?;
    }
    Ok(())
}

fn check_root(root: &Value) -> Result<(), RuntimeFailure> {
    let uri = as_text(get(as_map(root)?, "uri")?)?;
    if !uri.starts_with("file://") || reqwest::Url::parse(uri).is_err() {
        return Err(fail(FailureCode::McpProtocol));
    }
    Ok(())
}

fn elicitation_result(
    params: &Map,
    result: &Map,
    kind: McpIncomingKind,
    limits: &Limits,
) -> Result<(), RuntimeFailure> {
    // The pinned generated ElicitResult schema incorrectly restricts scalar numbers
    // to integers. Its authoritative TypeScript content union includes `number`.
    // Validate that union explicitly, then the actual requested form schema.
    if result
        .get("_meta")
        .is_some_and(|value| !matches!(value, Value::Map(_)))
    {
        return Err(fail(FailureCode::McpProtocol));
    }
    match as_text(get(result, "action")?)? {
        "accept" if kind == McpIncomingKind::Form => {
            let content = get(result, "content")?;
            form_content(content)?;
            schema(get(params, "requestedSchema")?, content, limits)
        },
        "accept" | "decline" | "cancel" if result.get("content").is_none() => Ok(()),
        _ => Err(fail(FailureCode::McpProtocol)),
    }
}

fn form_content(content: &Value) -> Result<(), RuntimeFailure> {
    for (_, value) in as_map(content)?.iter() {
        if !matches!(
            value,
            Value::Text(_) | Value::Integer(_) | Value::Float(_) | Value::Bool(_)
        ) && !matches!(value, Value::Array(values) if values.iter().all(|v| matches!(v, Value::Text(_))))
        {
            return Err(fail(FailureCode::McpProtocol));
        }
    }
    Ok(())
}

fn schema(schema: &Value, value: &Value, limits: &Limits) -> Result<(), RuntimeFailure> {
    let uri = "urn:htlk:mcp:client-value";
    let value =
        JsonDocument::from_value(value, limits).map_err(FailureCode::McpProtocol.redact())?;
    let validator = prepare_schema(schema, limits)?;
    if validator
        .validate(uri, &value, limits)
        .map_err(FailureCode::McpProtocol.redact())?
    {
        Ok(())
    } else {
        Err(fail(FailureCode::McpProtocol))
    }
}

fn prepare_schema(schema: &Value, limits: &Limits) -> Result<NativeSchemas, RuntimeFailure> {
    let schema =
        JsonDocument::from_value(schema, limits).map_err(FailureCode::McpProtocol.redact())?;
    let catalog = SchemaCatalog::new(vec![("urn:htlk:mcp:client-value".into(), schema)], limits)
        .map_err(FailureCode::McpProtocol.redact())?;
    NativeSchemas::compile(&catalog, NativeSchemaOptions::default(), limits)
        .map_err(FailureCode::McpProtocol.redact())
}
