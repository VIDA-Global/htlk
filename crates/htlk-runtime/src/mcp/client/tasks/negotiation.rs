//! Freeze task support and request augmentation before any dispatch.
use super::*;

impl McpClientSession {
    /// Interprets only the negotiated server's task capabilities. Receiving
    /// sampling/elicitation tasks is a separate, installed durable client service.
    ///
    /// # Errors
    /// Returns invalid response if a task capability has an invalid shape.
    pub fn task_capabilities(&self) -> Result<McpTaskCapabilities, McpTaskError> {
        let caps = map(self.initialization().value())?
            .get("capabilities")
            .ok_or(McpTaskError::InvalidResponse)?;
        let Some(tasks) = map(caps)?.get("tasks") else {
            return Ok(McpTaskCapabilities::default());
        };
        let tasks = map(tasks)?;
        let leaf = |key| -> Result<bool, McpTaskError> {
            tasks.get(key).map(map).transpose().map(|v| v.is_some())
        };
        let tool_call = tool_call(tasks)?;
        Ok(McpTaskCapabilities {
            tool_call,
            list: leaf("list")?,
            cancel: leaf("cancel")?,
        })
    }

    /// Validates and freezes descriptor taskSupport plus server capability rules
    /// before any request. `params` must contain the matching name and optional
    /// argument/_meta maps, with no preexisting task augmentation.
    ///
    /// # Errors
    /// Returns unsupported/invalid selection or malformed descriptor/parameters.
    pub fn prepare_tool_task_call(
        &self,
        descriptor: &JsonDocument,
        params: JsonDocument,
        mode: McpToolTaskMode,
    ) -> Result<McpPreparedToolCall, McpTaskError> {
        validate_mcp_descriptor(
            McpDescriptorKind::Tool,
            descriptor,
            self.representation_limits(),
        )
        .map_err(|_| McpTaskError::InvalidInput)?;
        let frozen_descriptor = descriptor.clone();
        let descriptor = map(descriptor.value()).map_err(|_| McpTaskError::InvalidInput)?;
        self.check_mode(mode, support(descriptor)?)?;
        let fields = map(params.value()).map_err(|_| McpTaskError::InvalidInput)?;
        check_fields(fields, descriptor)?;
        let params = augment(fields, mode, self.representation_limits())?;
        Ok(McpPreparedToolCall {
            session: self.clone(),
            descriptor: frozen_descriptor,
            params,
            mode,
            logical_key: self.fresh_task_key(),
        })
    }

    fn check_mode(&self, mode: McpToolTaskMode, support: &str) -> Result<(), McpTaskError> {
        let task = matches!(mode, McpToolTaskMode::Task { .. });
        if (task && (!self.task_capabilities()?.tool_call || support == "forbidden"))
            || (!task && support == "required")
        {
            return Err(McpTaskError::Unsupported);
        }
        if !matches!(support, "required" | "optional" | "forbidden") {
            return Err(McpTaskError::InvalidInput);
        }
        Ok(())
    }
}

fn tool_call(tasks: &Map) -> Result<bool, McpTaskError> {
    let tool_call = match tasks.get("requests") {
        None => false,
        Some(requests) => match map(requests)?.get("tools") {
            None => false,
            Some(tools) => map(tools)?.get("call").map(map).transpose()?.is_some(),
        },
    };
    Ok(tool_call)
}

fn support(descriptor: &Map) -> Result<&str, McpTaskError> {
    let support = match descriptor.get("execution") {
        None => "forbidden",
        Some(execution) => match map(execution)?.get("taskSupport") {
            None => "forbidden",
            Some(Value::Text(value)) => value.as_str(),
            _ => return Err(McpTaskError::InvalidInput),
        },
    };
    Ok(support)
}

fn check_fields(fields: &Map, descriptor: &Map) -> Result<(), McpTaskError> {
    if fields.get("name") != descriptor.get("name")
        || fields.get("task").is_some()
        || fields
            .get("arguments")
            .is_some_and(|v| !matches!(v, Value::Map(_)))
        || fields
            .get("_meta")
            .is_some_and(|v| !matches!(v, Value::Map(_)))
    {
        return Err(McpTaskError::InvalidInput);
    }
    if let Some(Value::Map(meta)) = fields.get("_meta")
        && meta
            .get("progressToken")
            .is_some_and(|v| !matches!(v, Value::Integer(_) | Value::Text(_)))
    {
        return Err(McpTaskError::InvalidInput);
    }
    Ok(())
}

fn augment(
    fields: &Map,
    mode: McpToolTaskMode,
    limits: &Limits,
) -> Result<JsonDocument, McpTaskError> {
    let mut entries: Vec<_> = fields
        .iter()
        .map(|(k, v)| (k.to_owned(), v.clone()))
        .collect();
    if let McpToolTaskMode::Task { ttl_ms } = mode {
        let task = match ttl_ms {
            None => object(vec![])?,
            Some(ms) => object(vec![(
                "ttl".into(),
                Value::Integer(i64::try_from(ms).map_err(|_| McpTaskError::InvalidInput)?),
            )])?,
        };
        entries.push(("task".into(), task));
    }
    let params = JsonDocument::from_value(&object(entries)?, limits)
        .map_err(|_| McpTaskError::InvalidInput)?;
    Ok(params)
}
