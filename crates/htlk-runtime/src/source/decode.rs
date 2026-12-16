//! Decode exact fields and validate the complete report against the encoder.
use super::*;
impl SourceSidecar {
    /// Decodes an authoritative report, retaining exact source identities and spans.
    ///
    /// # Errors
    /// Returns malformed metadata/version/identity or complete limits.
    pub fn from_value(value: &Value, limits: &Limits) -> Result<Self, RuntimeError> {
        cbor::encode(value, limits)?;
        let fields = exact_map(value, 2)?;
        let provenance = text(field(fields, "provenance")?)?
            .parse()
            .map_err(RuntimeError::corrupt)?;
        let Value::Array(values) = field(fields, "entries")? else {
            return Err(corrupt());
        };
        let entries = values
            .iter()
            .map(|value| entry(value, limits))
            .collect::<Result<_, _>>()?;
        let source = Self {
            provenance,
            entries,
        };
        source.to_value(limits).map_err(RuntimeError::corrupt)?;
        Ok(source)
    }
}
fn exact_map(value: &Value, count: usize) -> Result<&Map, RuntimeError> {
    let Value::Map(fields) = value else {
        return Err(corrupt());
    };
    if fields.len() != count {
        return Err(corrupt());
    }
    Ok(fields)
}
fn entry(value: &Value, limits: &Limits) -> Result<SourceEntry, RuntimeError> {
    let f = exact_map(value, 5)?;
    let origin = origin(field(f, "origin")?)?;
    let span = span(field(f, "span")?)?;
    Ok(SourceEntry {
        canonical_path: canonical_path(f, limits)?,
        origin,
        span,
        declaration_name: optional(f, "declaration_name")?,
        description: optional(f, "description")?,
    })
}
fn canonical_path(fields: &Map, limits: &Limits) -> Result<JsonPointer, RuntimeError> {
    JsonPointer::new(text(field(fields, "canonical_path")?)?, limits).map_err(RuntimeError::corrupt)
}
fn optional(f: &Map, name: &str) -> Result<Option<String>, RuntimeError> {
    Ok(match field(f, name)? {
        Value::Null => None,
        value => Some(text(value)?.into()),
    })
}
fn origin(value: &Value) -> Result<SourceOrigin, RuntimeError> {
    let Value::Array(origin) = value else {
        return Err(corrupt());
    };
    Ok(match origin.as_slice() {
        [Value::Text(kind)] if kind == "inline" => SourceOrigin::Inline,
        [Value::Text(kind), package, module, path] if kind == "module" => SourceOrigin::Module {
            package_digest: text(package)?.parse().map_err(RuntimeError::corrupt)?,
            module_path: text(module)?.into(),
            source_path: text(path)?.into(),
        },
        [Value::Text(kind), reason] if kind == "synthetic" => SourceOrigin::Synthetic {
            reason: text(reason)?.into(),
        },
        _ => return Err(corrupt()),
    })
}
fn span(value: &Value) -> Result<Option<(u64, u64)>, RuntimeError> {
    Ok(match value {
        Value::Null => None,
        Value::Array(a) => match a.as_slice() {
            [Value::Integer(start), Value::Integer(end)] if *start >= 0 && end >= start => {
                Some((*start as u64, *end as u64))
            }
            _ => return Err(corrupt()),
        },
        _ => return Err(corrupt()),
    })
}
