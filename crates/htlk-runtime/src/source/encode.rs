//! Preflight authored data before allocating the complete detached representation.
use super::*;
impl SourceSidecar {
    /// Encodes a complete bounded detached report; it is never executable data.
    ///
    /// # Errors
    /// Returns invalid authored/synthetic spans or complete representation limits.
    pub fn to_value(&self, limits: &Limits) -> Result<Value, RuntimeError> {
        self.preflight(limits)?;
        let mut accounting = RecordAccounting::new(limits)?;
        accounting
            .collection(self.entries.len(), 1)
            .map_err(RuntimeError::invalid_input)?;
        let mut entries = Vec::new();
        for entry in &self.entries {
            let value = encode_entry(entry)?;
            accounting
                .value(&value, 2)
                .map_err(RuntimeError::invalid_input)?;
            entries.push(value);
        }
        let value = object([
            ("provenance", Value::Text(self.provenance.to_string())),
            ("entries", Value::Array(entries)),
        ])?;
        cbor::encode(&value, limits)?;
        Ok(value)
    }
    fn preflight(&self, limits: &Limits) -> Result<(), RuntimeError> {
        let mut preflight = RecordAccounting::new(limits)?;
        preflight
            .collection(self.entries.len(), 0)
            .map_err(RuntimeError::invalid_input)?;
        for entry in &self.entries {
            for token in entry.canonical_path.tokens() {
                preflight
                    .text(token, 1)
                    .map_err(RuntimeError::invalid_input)?;
            }
            preflight_origin(&entry.origin, &mut preflight)?;
            for text in [entry.declaration_name.as_ref(), entry.description.as_ref()]
                .into_iter()
                .flatten()
            {
                preflight
                    .text(text, 1)
                    .map_err(RuntimeError::invalid_input)?;
            }
        }
        Ok(())
    }
}
fn preflight_origin(
    origin: &SourceOrigin,
    preflight: &mut RecordAccounting<'_>,
) -> Result<(), RuntimeError> {
    match origin {
        SourceOrigin::Module {
            module_path,
            source_path,
            ..
        } => preflight
            .text(module_path, 1)
            .and_then(|()| preflight.text(source_path, 1))
            .map_err(RuntimeError::invalid_input)?,
        SourceOrigin::Synthetic { reason } => preflight
            .text(reason, 1)
            .map_err(RuntimeError::invalid_input)?,
        SourceOrigin::Inline => {}
    }
    Ok(())
}
fn encode_entry(entry: &SourceEntry) -> Result<Value, RuntimeError> {
    let origin = match &entry.origin {
        SourceOrigin::Inline => Value::Array(vec![Value::Text("inline".into())]),
        SourceOrigin::Module {
            package_digest,
            module_path,
            source_path,
        } => Value::Array(vec![
            Value::Text("module".into()),
            Value::Text(package_digest.to_string()),
            Value::Text(module_path.clone()),
            Value::Text(source_path.clone()),
        ]),
        SourceOrigin::Synthetic { reason } => Value::Array(vec![
            Value::Text("synthetic".into()),
            Value::Text(reason.clone()),
        ]),
    };
    let span = encode_span(entry)?;
    object([
        (
            "canonical_path",
            Value::Text(entry.canonical_path.to_string()),
        ),
        ("origin", origin),
        ("span", span),
        (
            "declaration_name",
            entry
                .declaration_name
                .clone()
                .map_or(Value::Null, Value::Text),
        ),
        (
            "description",
            entry.description.clone().map_or(Value::Null, Value::Text),
        ),
    ])
}
fn encode_span(entry: &SourceEntry) -> Result<Value, RuntimeError> {
    let span = match (entry.span, &entry.origin) {
        (None, SourceOrigin::Synthetic { .. }) => Value::Null,
        (Some((start, end)), origin)
            if !matches!(origin, SourceOrigin::Synthetic { .. })
                && start <= end
                && end <= i64::MAX as u64 =>
        {
            Value::Array(vec![
                Value::Integer(start as i64),
                Value::Integer(end as i64),
            ])
        }
        _ => return Err(invalid()),
    };
    Ok(span)
}
