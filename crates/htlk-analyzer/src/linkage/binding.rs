//! Cross-record MCP selection, extracted schema, and tool-interface integrity.

use htlk_cbor::{Limits, Map, Value};
use htlk_executable::cbor as htlk_cbor;
use std::collections::{BTreeMap, BTreeSet};

use crate::digest::Digest;
use crate::{
    BuiltinType, DocumentError as Error, DocumentFields, InferenceContext, InferenceRevision,
    JsonDocument, McpBinding, McpBindingKind as Kind, NodeFields, Port, PortTable, ValueTypeKind,
};

pub(crate) fn descriptor(
    binding: &McpBinding,
    f: &DocumentFields,
    l: &Limits,
) -> Result<(), Error> {
    let m = descriptor_map(binding, f)?;
    check_selection(m, binding.kind())?;
    match binding.kind() {
        Kind::Prompt { .. } => prompt_arguments(m).map(|_| ()),
        Kind::Tool {
            input_schema,
            output_schema,
            ..
        } => {
            tool_schema(m, "inputSchema", Some(*input_schema), f, l)?;
            tool_schema(m, "outputSchema", *output_schema, f, l)
        },
        Kind::Resource { .. } | Kind::Template { .. } => Ok(()),
    }
}

fn descriptor_map<'a>(binding: &McpBinding, f: &'a DocumentFields) -> Result<&'a Map, Error> {
    let json = f
        .documents
        .get(&binding.descriptor())
        .ok_or(Error::MissingRecord("descriptor document"))?;
    let Value::Map(m) = json.value() else {
        return Err(Error::InvalidDescriptor("object"));
    };
    Ok(m)
}

fn check_selection(m: &Map, kind: &Kind) -> Result<(), Error> {
    let (key, selected) = match kind {
        Kind::Tool { name, .. } | Kind::Prompt { name } => ("name", name),
        Kind::Resource { uri } => ("uri", uri),
        Kind::Template { uri_template } => ("uriTemplate", uri_template),
    };
    match m.get(key) {
        Some(Value::Text(actual)) if actual == selected => Ok(()),
        _ => Err(Error::InvalidDescriptor(key)),
    }
}

fn tool_schema(
    m: &Map,
    key: &'static str,
    id: Option<Digest>,
    f: &DocumentFields,
    l: &Limits,
) -> Result<(), Error> {
    let (id, schema) = match (id, m.get(key)) {
        (None, None) => return Ok(()),
        (Some(id), Some(schema)) => (id, schema),
        (Some(_), None) => return Err(Error::InvalidDescriptor(key)),
        (None, Some(_)) => return Err(Error::ToolSchemaMismatch(key)),
    };
    let stored = f
        .documents
        .get(&id)
        .ok_or(Error::MissingRecord("tool schema document"))?;
    // A callable schema must establish an object-root constraint. Full
    // admission (including reference chains) belongs to schema resolution.
    if !matches!(schema, Value::Map(_)) {
        return Err(Error::InvalidDescriptor(key));
    }
    let extracted = JsonDocument::from_value(schema, l)?;
    if extracted.digest() != id || extracted.as_bytes() != stored.as_bytes() {
        return Err(Error::ToolSchemaMismatch(key));
    }
    Ok(())
}

pub(crate) fn ports(n: &NodeFields, binding: &McpBinding, f: &DocumentFields) -> Result<(), Error> {
    match binding.kind() {
        Kind::Tool { input_schema, .. } => {
            schema_port(&n.inputs, "arguments", *input_schema)?;
            builtin_output(&n.outputs, BuiltinType::McpToolResult)
        },
        Kind::Resource { .. } if !n.inputs.is_empty() => Err(Error::McpInterfaceMismatch),
        Kind::Resource { .. } => builtin_output(&n.outputs, BuiltinType::McpResourceResult),
        Kind::Prompt { .. } => prompt_ports(n, binding, f),
        Kind::Template { .. } => Ok(()), // The caller supplies the parsed variables to template_ports.
    }
}

fn prompt_ports(n: &NodeFields, binding: &McpBinding, f: &DocumentFields) -> Result<(), Error> {
    builtin_output(&n.outputs, BuiltinType::McpPromptResult)?;

    let fields = argument_fields(n)?;
    let m = descriptor_map(binding, f)?;
    // Bound repeated-use work by each node's encoded argument fields.
    // The descriptor itself is fully checked once by descriptor().
    let count = argument_array(m)?.len();
    if fields.len() != count {
        return Err(Error::McpInterfaceMismatch);
    }
    let expected = prompt_arguments(m)?;
    for (name, port) in fields {
        if expected.get(name.as_str()) != Some(&port.required())
            || !matches!(
                port.value_type().kind(),
                ValueTypeKind::Builtin(BuiltinType::String)
            )
        {
            return Err(Error::McpInterfaceMismatch);
        }
    }
    Ok(())
}

fn argument_fields(n: &NodeFields) -> Result<&[(String, Port)], Error> {
    let port = n
        .inputs
        .get("arguments")
        .filter(|p| p.required())
        .ok_or(Error::McpInterfaceMismatch)?;
    if n.inputs.len() != 1 {
        return Err(Error::McpInterfaceMismatch);
    }
    let ValueTypeKind::Record(fields) = port.value_type().kind() else {
        return Err(Error::McpInterfaceMismatch);
    };
    Ok(fields)
}

pub(crate) fn inference(
    binding: &McpBinding,
    f: &DocumentFields,
    l: &Limits,
    cache: &mut BTreeMap<(Digest, Digest), InferenceContext>,
) -> Result<(), Error> {
    let Some(policy) = binding.result_policy() else {
        return Ok(());
    };
    let Some(adopted) = &policy.inferred_schema else {
        return Ok(());
    };
    let key = (adopted.schema, adopted.evidence);
    let context = if let Some(context) = cache.get(&key) {
        *context
    } else {
        let schema = f
            .documents
            .get(&adopted.schema)
            .ok_or(Error::MissingRecord("inferred schema"))?;
        let evidence = f
            .documents
            .get(&adopted.evidence)
            .ok_or(Error::MissingRecord("inference evidence"))?;
        let revision = InferenceRevision::from_documents(schema.clone(), evidence.clone(), l)?;
        let context = revision.context();
        cache.insert(key, context);
        context
    };
    let expected = InferenceContext {
        server: binding.server().digest(l)?,
        descriptor: binding.descriptor(),
        extraction_policy: policy
            .extraction
            .digest(l)
            .map_err(htlk_executable::MetadataError::from)?,
    };
    if context != expected {
        return Err(crate::InferenceError::Context.into());
    }
    Ok(())
}

fn builtin_output(table: &PortTable, ty: BuiltinType) -> Result<(), Error> {
    if table.len() == 1
        && table.get("value").is_some_and(|p| {
            p.required()
                && matches!(p.value_type().kind(), ValueTypeKind::Builtin(actual) if *actual == ty)
        })
    {
        Ok(())
    } else {
        Err(Error::McpInterfaceMismatch)
    }
}

pub(crate) fn template_ports(n: &NodeFields, variables: &BTreeSet<&str>) -> Result<(), Error> {
    builtin_output(&n.outputs, BuiltinType::McpResourceResult)?;
    let fields = argument_fields(n)?;
    if fields.len() != variables.len()
        || fields.iter().any(|(name, p)| {
            !variables.contains(name.as_str())
                || !p.required()
                || !matches!(
                    p.value_type().kind(),
                    ValueTypeKind::Builtin(BuiltinType::String)
                )
        })
    {
        return Err(Error::McpInterfaceMismatch);
    }
    Ok(())
}

fn argument_array(m: &Map) -> Result<&[Value], Error> {
    match m.get("arguments") {
        None => Ok(&[]),
        Some(Value::Array(v)) => Ok(v),
        _ => Err(Error::InvalidDescriptor("arguments")),
    }
}

fn prompt_arguments(m: &Map) -> Result<BTreeMap<&str, bool>, Error> {
    let mut result = BTreeMap::new();
    for arg in argument_array(m)? {
        let Value::Map(arg) = arg else {
            return Err(Error::InvalidDescriptor("prompt argument"));
        };
        let Some(Value::Text(name)) = arg.get("name") else {
            return Err(Error::InvalidDescriptor("argument name"));
        };
        let required = match arg.get("required") {
            None => false,
            Some(Value::Bool(v)) => *v,
            _ => return Err(Error::InvalidDescriptor("argument required")),
        };
        if arg
            .get("description")
            .is_some_and(|v| !matches!(v, Value::Text(_)))
        {
            return Err(Error::InvalidDescriptor("argument description"));
        }
        if result.insert(name.as_str(), required).is_some() {
            return Err(Error::InvalidDescriptor("duplicate argument"));
        }
    }
    Ok(result)
}

fn schema_port(table: &PortTable, name: &str, digest: Digest) -> Result<(), Error> {
    let valid = table.len() == 1
        && table.get(name).is_some_and(|p| {
            p.required()
                && matches!(p.value_type().kind(), ValueTypeKind::Schema(id) if *id == digest)
        });
    if valid {
        Ok(())
    } else {
        Err(Error::McpInterfaceMismatch)
    }
}
