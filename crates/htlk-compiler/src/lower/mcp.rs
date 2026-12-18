use super::*;
use crate::input::{array, field, map, text};
type Interface = (McpBindingKind, PortTable, ValueType);
impl Session<'_> {
    pub(super) fn mcp(
        &mut self,
        kind: CatalogKind,
        server: &str,
        selection: &str,
        b: &Block,
    ) -> Result<node::NodeInterface> {
        let (binding, inputs, outputs) = self.binding(kind, server, selection, b.pin.as_deref())?;
        let retry = match &b.retry {
            Some(policy) => self.retry(policy)?,
            None => self.compiler.config.default_mcp_retry.clone(),
        };
        Ok((Operation::Mcp { binding, retry }, inputs, outputs))
    }
    fn retry(&self, retry: &BTreeMap<String, Expr>) -> Result<RetryPolicy> {
        let count = literal_value(&retry["max_attempts"])?;
        let on = literal_value(&retry["on"])?;
        let backoff = literal_value(&retry["backoff_ms"])?;
        let codes = array(&on)?
            .iter()
            .map(|v| text(v).map(str::to_owned))
            .collect::<Result<Vec<_>>>()?;
        let delays = array(&backoff)?
            .iter()
            .map(number)
            .collect::<Result<Vec<_>>>()?;
        RetryPolicy::new(number(&count)?, codes, delays, self.l()).map_err(crate::diagnostic::mcp)
    }
    fn binding(
        &mut self,
        kind: CatalogKind,
        alias: &str,
        selection: &str,
        pin: Option<&str>,
    ) -> Result<(Digest, PortTable, PortTable)> {
        let server = self
            .catalogs
            .servers
            .get(alias)
            .ok_or_else(|| fail("C_MCP", "unknown MCP server alias"))?
            .clone();
        let descriptor = self
            .catalogs
            .lookup(&server, kind, selection, self.l())?
            .ok_or_else(|| fail("C_MCP", "unknown MCP selection"))?
            .clone();

        check_pin(pin, &descriptor)?;
        let (kind, inputs, output) = self.interface(kind, &server, selection, &descriptor)?;
        let binding = McpBinding::new(server, descriptor.digest(), kind, self.l())
            .map_err(crate::diagnostic::mcp)?;
        let id = self.store_binding(binding, descriptor)?;
        Ok((id, inputs, one_port("value", output, self.l())?))
    }
    fn store_binding(&mut self, binding: McpBinding, descriptor: JsonDocument) -> Result<Digest> {
        for id in binding.schema_roots().chain(binding.inference_evidence()) {
            if !self.pool.documents.contains_key(&id) {
                let document = self
                    .compiler
                    .config
                    .mcp_result_documents
                    .get(&id)
                    .ok_or_else(|| fail("C_SCHEMA", "missing adopted result schema or evidence"))?;
                self.pool.documents.insert(id, document.clone());
            }
        }
        let id = binding.digest(self.l()).map_err(crate::diagnostic::mcp)?;
        self.pool.documents.insert(descriptor.digest(), descriptor);
        self.pool.bindings.insert(id, binding);
        Ok(id)
    }
    fn interface(
        &mut self,
        kind: CatalogKind,
        server: &ServerIdentity,
        selection: &str,
        descriptor: &JsonDocument,
    ) -> Result<Interface> {
        match kind {
            CatalogKind::Tool => self.tool(server, selection, descriptor),
            CatalogKind::Resource => Ok((
                McpBindingKind::Resource {
                    uri: selection.into(),
                },
                PortTable::default(),
                ValueType::builtin(BuiltinType::McpResourceResult),
            )),
            CatalogKind::Template => self.template_interface(selection),
            CatalogKind::Prompt => self.prompt_interface(selection, descriptor),
        }
    }
    fn tool(
        &mut self,
        server: &ServerIdentity,
        selection: &str,
        descriptor: &JsonDocument,
    ) -> Result<Interface> {
        let d = map(descriptor.value())?;
        let input = JsonDocument::from_value(field(d, "inputSchema")?, self.l())
            .map_err(crate::diagnostic::schema)?;
        let output = d
            .get("outputSchema")
            .map(|value| JsonDocument::from_value(value, self.l()))
            .transpose()
            .map_err(crate::diagnostic::schema)?;
        let input_id = input.digest();
        let output_id = output.as_ref().map(JsonDocument::digest);
        self.pool.documents.insert(input_id, input);
        if let Some(output) = output {
            self.pool.documents.insert(output.digest(), output);
        }
        let result_policy = Box::new(
            self.compiler
                .tool_result_policy(server, descriptor.digest())?,
        );
        Ok((
            McpBindingKind::Tool {
                name: selection.into(),
                input_schema: input_id,
                output_schema: output_id,
                result_policy,
            },
            one_port(
                "arguments",
                self.make_type(ValueTypeKind::Schema(input_id))?,
                self.l(),
            )?,
            ValueType::builtin(BuiltinType::McpToolResult),
        ))
    }
    fn template_interface(&self, selection: &str) -> Result<Interface> {
        let names = uri_template_variables(selection, self.l()).map_err(crate::diagnostic::mcp)?;
        let fields = names
            .into_iter()
            .map(|n| {
                (
                    n.to_owned(),
                    Port::new(ValueType::builtin(BuiltinType::String), true),
                )
            })
            .collect();
        Ok((
            McpBindingKind::Template {
                uri_template: selection.into(),
            },
            one_port(
                "arguments",
                self.make_type(ValueTypeKind::Record(fields))?,
                self.l(),
            )?,
            ValueType::builtin(BuiltinType::McpResourceResult),
        ))
    }
    fn prompt_interface(&self, selection: &str, descriptor: &JsonDocument) -> Result<Interface> {
        let fields = prompt_fields(descriptor)?;
        Ok((
            McpBindingKind::Prompt {
                name: selection.into(),
            },
            one_port(
                "arguments",
                self.make_type(ValueTypeKind::Record(fields))?,
                self.l(),
            )?,
            ValueType::builtin(BuiltinType::McpPromptResult),
        ))
    }
}
fn prompt_fields(descriptor: &JsonDocument) -> Result<Vec<(String, Port)>> {
    let d = map(descriptor.value())?;
    let mut fields = vec![];
    if let Some(arguments) = d.get("arguments") {
        for a in array(arguments)? {
            let a = map(a)?;
            let name = text(field(a, "name")?)?;
            let required = matches!(a.get("required"), Some(Value::Bool(true)));
            fields.push((
                name.into(),
                Port::new(ValueType::builtin(BuiltinType::String), required),
            ));
        }
    }
    Ok(fields)
}
fn number(v: &Value) -> Result<u64> {
    match v {
        Value::Integer(n) => {
            u64::try_from(*n).map_err(|_| fail("C_MCP", "negative retry count/delay"))
        }
        _ => Err(fail("C_MCP", "retry count/delays must be integers")),
    }
}
fn check_pin(pin: Option<&str>, descriptor: &JsonDocument) -> Result<()> {
    if let Some(pin) = pin {
        let pin: Digest = pin.parse().map_err(crate::diagnostic::mcp)?;
        if pin != descriptor.digest() {
            return Err(fail("C_MCP", "source pin mismatch"));
        }
    }
    Ok(())
}
