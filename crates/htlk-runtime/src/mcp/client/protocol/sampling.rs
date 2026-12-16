//! Enforce negotiated sampling modalities and correlate uses with results.
use super::*;
fn blocks(content: &Value) -> &[Value] {
    match content {
        Value::Array(blocks) => blocks,
        block => std::slice::from_ref(block),
    }
}
pub(in crate::mcp::client) fn sampling_service(params: &Map) -> McpClientService {
    let tools = params.get("tools").is_some()
        || params.get("toolChoice").is_some()
        || matches!(params.get("messages"), Some(Value::Array(messages)) if messages.iter().any(|message|
            as_map(message).ok().and_then(|message| message.get("content")).is_some_and(|content|
                blocks(content).iter().any(|block| as_map(block).is_ok_and(|block|
                    matches!(block.get("type"), Some(Value::Text(kind)) if kind == "tool_use" || kind == "tool_result"))))));
    let context = params
        .get("includeContext")
        .is_some_and(|v| v != &Value::Text("none".into()));
    match (tools, context) {
        (true, true) => McpClientService::SamplingToolsContext,
        (true, false) => McpClientService::SamplingTools,
        (false, true) => McpClientService::SamplingContext,
        (false, false) => McpClientService::Sampling,
    }
}
fn binary(content: &Value, limits: &Limits) -> Result<(), RuntimeFailure> {
    for block in blocks(content) {
        let block = as_map(block)?;
        crate::mcp::protocol::content_binary(block, limits)
            .map_err(FailureCode::McpProtocol.redact())?;
        if block.get("type") == Some(&Value::Text("tool_result".into())) {
            binary(get(block, "content")?, limits)?;
        }
    }
    Ok(())
}
pub(super) fn sampling_request(
    params: &Map,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<(), RuntimeFailure> {
    let tools = capabilities(params, config)?;
    declarations(params, limits)?;
    let Value::Array(messages) = get(params, "messages")? else {
        return Err(fail(FailureCode::McpProtocol));
    };
    let mut history = History::default();
    for message in messages {
        history.message(message, tools, limits)?;
    }
    if !history.pending.is_empty() {
        return Err(fail(FailureCode::McpProtocol));
    }
    Ok(())
}
fn capabilities(params: &Map, config: &McpClientConfig) -> Result<bool, RuntimeFailure> {
    if config.handler(sampling_service(params)).is_none() {
        return Err(fail(FailureCode::McpProtocol));
    }
    let tools = config.handler(McpClientService::SamplingTools).is_some();
    if !tools && (params.get("tools").is_some() || params.get("toolChoice").is_some()) {
        return Err(fail(FailureCode::McpProtocol));
    }
    if params
        .get("includeContext")
        .is_some_and(|v| v != &Value::Text("none".into()))
        && config.handler(McpClientService::SamplingContext).is_none()
    {
        return Err(fail(FailureCode::McpProtocol));
    }
    if !matches!(params.get("maxTokens"), Some(Value::Integer(n)) if *n > 0) {
        return Err(fail(FailureCode::McpProtocol));
    }
    Ok(tools)
}
fn declarations(params: &Map, limits: &Limits) -> Result<(), RuntimeFailure> {
    if let Some(Value::Array(declarations)) = params.get("tools") {
        let mut names = BTreeSet::new();
        for declaration in declarations {
            let declaration = as_map(declaration)?;
            if !names.insert(as_text(get(declaration, "name")?)?) {
                return Err(fail(FailureCode::McpProtocol));
            }
            tool_schemas(declaration, limits)?;
        }
    }
    Ok(())
}
fn tool_schemas(declaration: &Map, limits: &Limits) -> Result<(), RuntimeFailure> {
    prepare_schema(get(declaration, "inputSchema")?, limits)?;
    if let Some(schema) = declaration.get("outputSchema") {
        prepare_schema(schema, limits)?;
    }
    Ok(())
}
#[derive(Default)]
struct History<'a> {
    pending: BTreeSet<&'a str>,
    used: BTreeSet<&'a str>,
}
impl<'a> History<'a> {
    fn message(
        &mut self,
        message: &'a Value,
        tools: bool,
        limits: &Limits,
    ) -> Result<(), RuntimeFailure> {
        let message = as_map(message)?;
        let role = as_text(get(message, "role")?)?;
        let content = get(message, "content")?;
        binary(content, limits)?;
        let parts = blocks(content);
        let results = parts
            .iter()
            .filter(|b| {
                as_map(b).is_ok_and(|b| b.get("type") == Some(&Value::Text("tool_result".into())))
            })
            .count();
        if !self.pending.is_empty() || results != 0 {
            return self.results(parts, role, results, tools);
        }
        self.uses(parts, role, tools)
    }
    fn results(
        &mut self,
        parts: &[Value],
        role: &str,
        results: usize,
        tools: bool,
    ) -> Result<(), RuntimeFailure> {
        if !tools || role != "user" || results != parts.len() || self.pending.len() != results {
            return Err(fail(FailureCode::McpProtocol));
        }
        for part in parts {
            self.remove(part)?;
        }
        Ok(())
    }
    fn remove(&mut self, part: &Value) -> Result<(), RuntimeFailure> {
        if !self
            .pending
            .remove(as_text(get(as_map(part)?, "toolUseId")?)?)
        {
            return Err(fail(FailureCode::McpProtocol));
        }
        Ok(())
    }
    fn uses(&mut self, parts: &'a [Value], role: &str, tools: bool) -> Result<(), RuntimeFailure> {
        for part in parts {
            let part = as_map(part)?;
            if part.get("type") == Some(&Value::Text("tool_use".into())) {
                if !tools || role != "assistant" {
                    return Err(fail(FailureCode::McpProtocol));
                }
                let id = as_text(get(part, "id")?)?;
                if !self.used.insert(id) {
                    return Err(fail(FailureCode::McpProtocol));
                }
                self.pending.insert(id);
            }
        }
        Ok(())
    }
}
pub(super) fn sampling_result(
    params: &Map,
    result: &Map,
    config: &McpClientConfig,
    limits: &Limits,
) -> Result<(), RuntimeFailure> {
    let content = get(result, "content")?;
    binary(content, limits)?;
    let mut uses = BTreeSet::new();
    for block in blocks(content) {
        check_block(block, result, params, config, limits, &mut uses)?;
    }
    let choice = params
        .get("toolChoice")
        .and_then(|v| as_map(v).ok())
        .and_then(|v| v.get("mode"));
    if (choice == Some(&Value::Text("required".into())) && uses.is_empty())
        || (choice == Some(&Value::Text("none".into())) && !uses.is_empty())
    {
        return Err(fail(FailureCode::McpProtocol));
    }
    Ok(())
}
fn check_block<'a>(
    block: &'a Value,
    result: &Map,
    params: &Map,
    config: &McpClientConfig,
    limits: &Limits,
    uses: &mut BTreeSet<&'a str>,
) -> Result<(), RuntimeFailure> {
    let block = as_map(block)?;
    match as_text(get(block, "type")?)? {
        "tool_result" => return Err(fail(FailureCode::McpProtocol)),
        "tool_use" => {
            check_use(block, result, config, uses)?;
            check_input(block, params, limits)?;
        }
        _ => {}
    }
    Ok(())
}
fn check_use<'a>(
    block: &'a Map,
    result: &Map,
    config: &McpClientConfig,
    uses: &mut BTreeSet<&'a str>,
) -> Result<(), RuntimeFailure> {
    if config.handler(McpClientService::SamplingTools).is_none()
        || get(result, "role")? != &Value::Text("assistant".into())
        || !uses.insert(as_text(get(block, "id")?)?)
    {
        return Err(fail(FailureCode::McpProtocol));
    }
    Ok(())
}
fn check_input(block: &Map, params: &Map, limits: &Limits) -> Result<(), RuntimeFailure> {
    let Value::Array(tools) = get(params, "tools")? else {
        return Err(fail(FailureCode::McpProtocol));
    };
    let name = get(block, "name")?;
    let tool = tools
        .iter()
        .find(|tool| as_map(tool).is_ok_and(|fields| fields.get("name") == Some(name)))
        .ok_or_else(FailureCode::McpProtocol.on_missing())?;
    schema(
        get(as_map(tool)?, "inputSchema")?,
        get(block, "input")?,
        limits,
    )?;
    Ok(())
}
