use crate::cbor as htlk_cbor;
use htlk_cbor::{LimitKind, Limits, Map, Value};

use super::{ExpressionError, wire};
use crate::digest::{Digest, RecordKind, record_digest};
use crate::{Identifier, Port};

/// One literal text segment or statically named substitution slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplatePart {
    /// Exact text, with whitespace and Unicode spelling preserved.
    Text(String),
    /// A parameter's local name. Repeated slots remain in order.
    Slot(Identifier),
}

/// Immutable canonical prompt-template metadata, not an LLM invocation.
///
/// Parameters are exposed in UTF-8 name order and have string, integer, float or Boolean
/// types. The analyzer checks exact declaration/slot name coverage. Rendering and
/// use-site argument compatibility require analyzer/runtime integration; this
/// type does not execute or substitute text.
/// Floats render as shortest round-trip JCS/ECMAScript numbers; their text need
/// not retain a decimal marker, but argument checking preserves float identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptTemplate {
    parameters: Vec<(Identifier, Port)>,
    parts: Vec<TemplatePart>,
}

impl PromptTemplate {
    /// Normalizes authored parts by removing empty text and joining adjacent text.
    ///
    /// # Errors
    /// Returns record/type/name errors or resource/allocation failures.
    pub fn new(
        parameters: Vec<(Identifier, Port)>,
        parts: Vec<TemplatePart>,
        limits: &Limits,
    ) -> Result<Self, ExpressionError> {
        let authored = Self { parameters, parts };
        let value = authored.to_value(limits)?;
        let result = Self::parse(&value, limits, true)?;
        result.to_value(limits)?;
        Ok(result)
    }

    /// Borrows parameters in decoded UTF-8 name order.
    pub fn parameters(&self) -> &[(Identifier, Port)] {
        &self.parameters
    }

    /// Borrows canonical text/slot parts in semantic order.
    pub fn parts(&self) -> &[TemplatePart] {
        &self.parts
    }

    /// Produces the canonical template record with bounded conversion.
    ///
    /// # Errors
    /// Returns invalid parameter-type, limit, or allocation failures.
    pub fn to_value(&self, limits: &Limits) -> Result<Value, ExpressionError> {
        let mut b = wire::Builder::new(limits)?;
        b.accounting.collection(2, 0)?;
        let parameters_key = b.string("parameters", 1)?;

        let parameters = self.parameter_value(&mut b)?;
        let parts_key = b.string("parts", 1)?;
        let parts = self.parts_value(&mut b)?;
        Ok(Value::Map(Map::try_from_entries([
            (parameters_key, parameters),
            (parts_key, parts),
        ])?))
    }

    fn parameter_value(&self, b: &mut wire::Builder<'_>) -> Result<Value, ExpressionError> {
        b.accounting.collection(self.parameters.len(), 1)?;
        let mut parameters = Vec::new();
        for (name, port) in &self.parameters {
            let key = b.string(name.as_str(), 2)?;
            wire::push(&mut parameters, (key, b.parameter(port, 2)?))?;
        }
        Ok(Value::Map(Map::try_from_entries(parameters)?))
    }

    fn parts_value(&self, b: &mut wire::Builder<'_>) -> Result<Value, ExpressionError> {
        b.accounting.collection(self.parts.len(), 1)?;
        let mut parts = Vec::new();
        for part in &self.parts {
            let value = match part {
                TemplatePart::Text(s) => b.text(s, 2)?,
                TemplatePart::Slot(name) => {
                    let mut v = b.tagged("slot", 2, 2)?;
                    wire::push(&mut v, b.text(name.as_str(), 3)?)?;
                    Value::Array(v)
                },
            };
            wire::push(&mut parts, value)?;
        }
        Ok(Value::Array(parts))
    }

    /// Reads canonical template data without repairing parts.
    ///
    /// # Errors
    /// Returns codec, record-shape, type or canonicality failures.
    pub fn from_value(value: &Value, limits: &Limits) -> Result<Self, ExpressionError> {
        htlk_cbor::encode(value, limits)?;
        Self::parse(value, limits, false)
    }

    /// Encodes one canonical template record.
    ///
    /// # Errors
    /// Returns resource or allocation failures.
    pub fn encode(&self, limits: &Limits) -> Result<Vec<u8>, ExpressionError> {
        Ok(htlk_cbor::encode(&self.to_value(limits)?, limits)?)
    }

    /// Decodes exactly one canonical template record.
    ///
    /// # Errors
    /// Returns codec, record-shape, type or canonicality failures.
    pub fn decode(bytes: &[u8], limits: &Limits) -> Result<Self, ExpressionError> {
        Self::parse(&htlk_cbor::decode(bytes, limits)?, limits, false)
    }

    /// Computes record_digest("template", record) from the compiler specification:
    /// raw `htlk.template/0.1\n` prefix followed by canonical record bytes.
    ///
    /// # Errors
    /// Returns resource or allocation failures during canonical encoding.
    pub fn digest(&self, limits: &Limits) -> Result<Digest, ExpressionError> {
        Ok(record_digest(
            RecordKind::Template,
            &self.to_value(limits)?,
            limits,
        )?)
    }

    fn parse(value: &Value, limits: &Limits, normalize: bool) -> Result<Self, ExpressionError> {
        let Value::Map(map) = value else {
            return Err(ExpressionError::InvalidShape("template record"));
        };
        if map.len() != 2 || map.get("parameters").is_none() || map.get("parts").is_none() {
            return Err(ExpressionError::InvalidShape("template fields"));
        }
        let Some(Value::Map(params)) = map.get("parameters") else {
            return Err(ExpressionError::InvalidShape("template parameters"));
        };

        let parameters = Self::parse_parameters(params, limits)?;
        let parts = Self::parse_parts(map.get("parts").expect("field checked"), limits, normalize)?;
        Ok(Self { parameters, parts })
    }

    fn parse_parameters(
        params: &Map,
        limits: &Limits,
    ) -> Result<Vec<(Identifier, Port)>, ExpressionError> {
        let mut parameters = Vec::new();
        for (key, value) in params.iter() {
            wire::push(
                &mut parameters,
                (
                    key.parse::<Identifier>()?,
                    wire::parse_parameter(value, limits)?,
                ),
            )?;
        }
        parameters.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok(parameters)
    }

    fn parse_parts(
        value: &Value,
        limits: &Limits,
        normalize: bool,
    ) -> Result<Vec<TemplatePart>, ExpressionError> {
        let mut parts = Vec::new();
        for value in wire::array(value, "template parts")? {
            match value {
                Value::Text(s) => append_text(&mut parts, s, limits.max_document_bytes, normalize)?,
                Value::Array(v)
                    if v.len() == 2 && matches!(&v[0], Value::Text(tag) if tag == "slot") =>
                {
                    wire::push(&mut parts, TemplatePart::Slot(wire::name(&v[1])?))?;
                },
                _ => return Err(ExpressionError::InvalidShape("template part")),
            }
        }
        Ok(parts)
    }
}

fn append_text(
    parts: &mut Vec<TemplatePart>,
    s: &str,
    maximum: usize,
    normalize: bool,
) -> Result<(), ExpressionError> {
    if !normalize && (s.is_empty() || matches!(parts.last(), Some(TemplatePart::Text(_)))) {
        return Err(ExpressionError::NonCanonical("template literal segments"));
    }
    if s.is_empty() {
        return Ok(());
    }
    if let Some(TemplatePart::Text(previous)) = parts.last_mut() {
        if s.len() > maximum.saturating_sub(previous.len()) {
            return Err(ExpressionError::LimitExceeded {
                limit: LimitKind::DocumentBytes,
                maximum,
            });
        }
        previous
            .try_reserve_exact(s.len())
            .map_err(wire::allocation)?;
        previous.push_str(s);
        Ok(())
    } else {
        wire::push(parts, TemplatePart::Text(wire::owned(s)?))
    }
}

#[test]
fn malformed_template_diagnostics_identify_the_invalid_component() {
    let limits = Limits::default();
    for (source, expected) in [
        (
            r#"{"parameters":{},"parts":false}"#,
            "Template parts must be an array.",
        ),
        (
            r#"{"parameters":[],"parts":[]}"#,
            "Template parameters must be a map of names to port declarations.",
        ),
        (
            r#"{"parts":[]}"#,
            "A template record must contain exactly the parameters and parts fields.",
        ),
    ] {
        let document = crate::JsonDocument::new(source.as_bytes(), &limits).unwrap();
        let error = PromptTemplate::from_value(document.value(), &limits).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}
