//! Actual-value constraints and typed projections for checked expression execution.
mod builtin;
mod projection;
pub(crate) mod schema;
#[cfg(test)]
mod tests;
use crate::Port;
pub(crate) use projection::project;

use crate::{
    BuiltinType as P, EvaluationError as Error, EvaluationMeter, EvaluationResult, EvaluationUsage,
    EvaluationValue as ResultValue, EvaluatorLimits, JsonDocument, JsonError, McpValidationError,
    NativeSchemas, PathStep, TypeContext, ValueType as T, ValueTypeKind as K,
};
use htlk_cbor::{Limits, Value};
use htlk_executable::cbor as htlk_cbor;

/// Checks a native value against an ordinary HTLK type, without coercion.
/// Records allow extra fields; only declared optional members may be absent.
///
/// # Errors
/// Returns incompatible value/type, required native schema support, or limits.
pub fn validate_typed_value(
    value: &Value,
    ty: &T,
    schemas: Option<&NativeSchemas>,
    codec: &Limits,
    policy: &EvaluatorLimits,
) -> Result<EvaluationUsage, Error> {
    ty.to_value(TypeContext::Value, codec)?;
    let mut meter = EvaluationMeter::new(policy, codec)?;
    require(value, ty, schemas, &mut meter)?;
    Ok(meter.usage())
}

/// Projects a checked value according to its declared type. Union projection
/// considers matching variants, so undeclared extra fields cannot leak through
/// a variant that does not declare the requested member.
///
/// # Errors
/// Returns type/projection/absence errors, unresolved schema projection, or limits.
pub fn project_typed_value(
    value: &Value,
    ty: &T,
    path: &[PathStep],
    schemas: Option<&NativeSchemas>,
    codec: &Limits,
    policy: &EvaluatorLimits,
) -> Result<EvaluationResult, Error> {
    ty.to_value(TypeContext::Value, codec)?;
    let mut meter = EvaluationMeter::new(policy, codec)?;
    let result = project(value, ty, path, schemas, &mut meter)?;
    Ok(EvaluationResult {
        value: result,
        usage: meter.usage(),
    })
}

pub(crate) fn require(
    value: &Value,
    ty: &T,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<(), Error> {
    if matches_type(value, ty, schemas, meter, 0)? {
        Ok(())
    } else {
        Err(Error::OperandType)
    }
}

fn matches_type(
    value: &Value,
    ty: &T,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
    depth: usize,
) -> Result<bool, Error> {
    if depth > meter.program_limits().max_depth {
        return Err(Error::Limit("value validation depth"));
    }
    meter.charge(1)?;
    meter.inspect(value)?;
    validate_kind(value, ty, schemas, meter, depth)
}

fn validate_kind(
    value: &Value,
    ty: &T,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
    depth: usize,
) -> Result<bool, Error> {
    match (ty.kind(), value) {
        (K::Builtin(p), _) => builtin::matches_builtin(value, *p, schemas, meter, depth),
        (K::List(item), Value::Array(items)) => {
            collection(items.iter(), item, schemas, meter, depth)
        },
        (K::Map(item), Value::Map(items)) => {
            collection(items.iter().map(|(_, v)| v), item, schemas, meter, depth)
        },
        (K::List(_) | K::Map(_), _) => Ok(false),
        (K::Record(fields), _) => record(value, fields, schemas, meter, depth),
        (K::Enum(variants), _) => variant(value, variants, meter),
        (K::Union(types), _) => union(value, types, schemas, meter, depth),
        (K::Schema(id), _) => schema(value, id, schemas, meter),
        (K::Var(_) | K::Function { .. }, _) => Err(Error::UnresolvedType),
    }
}

fn collection<'a>(
    items: impl Iterator<Item = &'a Value>,
    item: &T,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
    depth: usize,
) -> Result<bool, Error> {
    for value in items {
        meter.visit(1)?;
        if !matches_type(value, item, schemas, meter, depth + 1)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn record(
    value: &Value,
    fields: &[(String, Port)],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
    depth: usize,
) -> Result<bool, Error> {
    let Value::Map(map) = value else {
        return Ok(false);
    };
    for (name, port) in fields {
        meter.visit(1)?;
        meter.charge(name.len() as u64)?;
        match map.get(name) {
            Some(value) => {
                if !matches_type(value, port.value_type(), schemas, meter, depth + 1)? {
                    return Ok(false);
                }
            },
            None if port.required() => return Ok(false),
            None => (),
        }
    }
    Ok(true)
}

fn variant(
    value: &Value,
    variants: &[String],
    meter: &mut EvaluationMeter<'_>,
) -> Result<bool, Error> {
    let Value::Text(text) = value else {
        return Ok(false);
    };
    let levels = u64::from((usize::BITS - variants.len().leading_zeros()).max(1));
    meter.charge((text.len() as u64).saturating_mul(levels))?;
    Ok(variants.binary_search(text).is_ok())
}

fn union(
    value: &Value,
    types: &[T],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
    depth: usize,
) -> Result<bool, Error> {
    for ty in types {
        meter.visit(1)?;
        if matches_type(value, ty, schemas, meter, depth + 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn schema(
    value: &Value,
    id: &htlk_executable::digest::Digest,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<bool, Error> {
    let native = schemas.ok_or(Error::UnresolvedType)?;
    let Some(document) = json_value(value, meter)? else {
        return Ok(false);
    };
    Ok(native.validate_schema_document(id, &document, meter.program_limits())?)
}

fn matches_json(value: &Value, meter: &mut EvaluationMeter<'_>) -> Result<bool, Error> {
    use crate::execution::with_checks;
    let limits = meter.program_limits();
    if let Some(bytes) = with_checks(|cache| {
        cache.json.iter().rev().find_map(|(old, bytes, bounds)| {
            (bounds.max_depth == limits.max_depth
                && bounds.max_document_bytes == limits.max_document_bytes
                && old == value)
                .then_some(*bytes)
        })
    })
    .flatten()
    {
        inspect_collections(value, meter)?;
        meter.charge(bytes as u64)?;
        return Ok(true);
    }
    inspect_collections(value, meter)?;
    let Some(bytes) = json_bytes(value, meter.program_limits())? else {
        return Ok(false);
    };
    meter.charge(bytes as u64)?;
    remember_json(value, bytes, meter.program_limits());
    Ok(true)
}

fn json_bytes(value: &Value, limits: &Limits) -> Result<Option<usize>, Error> {
    let bytes = match JsonDocument::encoded_len(value, limits) {
        Ok(bytes) => bytes,
        Err(JsonError::UnsafeNumber | JsonError::UnsupportedValue) => return Ok(None),
        Err(JsonError::Codec(e)) => return Err(e.into()),
        Err(JsonError::LimitExceeded { .. }) => return Err(Error::Limit("JSON value")),
        Err(_) => return Err(Error::OperandType),
    };
    Ok(Some(bytes))
}

fn remember_json(value: &Value, bytes: usize, limits: &Limits) {
    use crate::execution::with_checks;
    if bytes <= 64 * 1024 {
        with_checks(|cache| {
            // Large state and small operands alternate during a guard.
            // Keep the same total canonical-byte limit across all operands.
            let mut used = cache.json.iter().map(|(_, n, _)| n).sum::<usize>();
            while cache.json.len() >= 8 || used + bytes > 64 * 1024 {
                let Some((_, evicted, _)) = cache.json.pop_front() else {
                    break;
                };
                used -= evicted;
            }
            cache.json.push_back((value.clone(), bytes, limits.clone()));
        });
    }
}

pub(crate) fn json_value(
    value: &Value,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Option<JsonDocument>, Error> {
    inspect_collections(value, meter)?;
    match JsonDocument::from_value(value, meter.program_limits()) {
        Ok(value) => {
            meter.charge(value.as_bytes().len() as u64)?;
            Ok(Some(value))
        },
        Err(JsonError::UnsafeNumber | JsonError::UnsupportedValue) => Ok(None),
        Err(JsonError::Codec(e)) => Err(e.into()),
        Err(JsonError::LimitExceeded { .. }) => Err(Error::Limit("JSON value")),
        Err(_) => Err(Error::OperandType),
    }
}

pub(crate) fn inspect_collections(
    value: &Value,
    meter: &mut EvaluationMeter<'_>,
) -> Result<(), Error> {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        meter.charge(1)?;
        match value {
            Value::Array(values) => {
                meter.visit(values.len() as u64)?;
                pending
                    .try_reserve(values.len())
                    .map_err(|_| Error::AllocationFailed)?;
                pending.extend(values);
            },
            Value::Map(values) => {
                meter.visit(values.len() as u64)?;
                pending
                    .try_reserve(values.len())
                    .map_err(|_| Error::AllocationFailed)?;
                pending.extend(values.iter().map(|(_, value)| value));
            },
            _ => (),
        }
    }
    Ok(())
}
