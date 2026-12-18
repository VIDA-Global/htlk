//! Explicit host-linked, metered content access and checked JSON utilities.
mod signatures;
mod text_ops;
use signatures::functions;

use crate::{
    EvaluationArgument as A, EvaluationError as E, EvaluationMeter, EvaluationValue as V,
    NativeCallContext, NativeFunction, NativeFunctionImpl, NativeRegistry, NativeRegistryError,
};
use htlk_executable::{
    BuiltinType as P, FunctionSignature, Identifier, JsonDocument, JsonPointer, Library, Port,
    TypeContext, ValueType as T, ValueTypeKind as K,
    cbor::{Limits, Map, Value},
    digest::Digest,
};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;

/// Builds the complete source-pinned `htlk.mcp-content` version-1 manifest.
/// This does not link implementations or grant their use to an executable.
///
/// # Errors
/// Returns bounded type/signature/manifest representation failures.
pub fn mcp_content_library(limits: &Limits) -> Result<Library, NativeRegistryError> {
    let records = functions(limits)?;
    let mut hash = Sha256::new();
    hash.update(b"htlk.mcp-content/1\n");
    for source in [
        include_bytes!("mod.rs").as_slice(),
        include_bytes!("signatures.rs").as_slice(),
        include_bytes!("text_ops.rs").as_slice(),
        htlk_executable::implementation_digest().as_bytes(),
    ] {
        hash.update((source.len() as u64).to_be_bytes());
        hash.update(source);
    }
    Ok(Library::new(
        "htlk.mcp-content".into(),
        "1".into(),
        Digest::from_bytes(hash.finalize().into()),
        records
            .into_iter()
            .map(|(name, signature, _)| (name, signature))
            .collect(),
        limits,
    )?)
}

/// Explicitly links the complete shipped pure content library and returns its manifest.
/// The empty registry remains empty until a trusted host calls this function.
///
/// # Errors
/// Returns duplicate linking, incomplete implementation or bounded metadata failures.
pub fn link_mcp_content_library(
    registry: &mut NativeRegistry,
    limits: &Limits,
) -> Result<Library, NativeRegistryError> {
    let manifest = mcp_content_library(limits)?;
    let implementations = functions(limits)?
        .into_iter()
        .map(|(name, _, implementation)| Ok((name, NativeFunction::new(implementation, 1)?)))
        .collect::<Result<BTreeMap<_, _>, NativeRegistryError>>()?;
    registry.register(manifest.clone(), implementations)?;
    Ok(manifest)
}

fn value(arguments: &[A], index: usize) -> Result<&Value, E> {
    match arguments.get(index) {
        Some(A::Value(V::Present(value))) => Ok(value),
        _ => Err(E::OperandType),
    }
}

fn map(value: &Value) -> Result<&Map, E> {
    if let Value::Map(value) = value {
        Ok(value)
    } else {
        Err(E::OperandType)
    }
}

fn text(value: &Value) -> Result<&str, E> {
    if let Value::Text(value) = value {
        Ok(value)
    } else {
        Err(E::OperandType)
    }
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value, E> {
    map(value)?.get(name).ok_or(E::InvalidProjection)
}

fn array(value: &Value) -> Result<&[Value], E> {
    if let Value::Array(value) = value {
        Ok(value)
    } else {
        Err(E::OperandType)
    }
}

fn optional(value: Option<&Value>, meter: &mut EvaluationMeter<'_>) -> Result<V, E> {
    value.map_or(Ok(V::Absent), |value| {
        Ok(V::Present(meter.copy_value(value)?))
    })
}

fn content(arguments: &[A]) -> Result<&[Value], E> {
    array(field(
        field(value(arguments, 0)?, "protocol_result")?,
        "content",
    )?)
}

fn text_blocks(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let blocks = content(arguments)?;
    meter.visit(blocks.len() as u64)?;
    let mut values = Vec::new();
    for block in blocks {
        if is_text(block)? {
            values.try_reserve(1).map_err(|_| E::AllocationFailed)?;
            values.push(meter.copy_value(field(block, "text")?)?);
        }
    }
    Ok(V::Present(meter.copy_value(&Value::Array(values))?))
}

fn is_text(block: &Value) -> Result<bool, E> {
    Ok(text(field(block, "type")?)? == "text")
}

fn content_kinds(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let blocks = content(arguments)?;
    meter.visit(blocks.len() as u64)?;
    let mut values = Vec::new();
    values
        .try_reserve_exact(blocks.len())
        .map_err(|_| E::AllocationFailed)?;
    for block in blocks {
        values.push(meter.copy_value(field(block, "type")?)?);
    }
    Ok(V::Present(meter.copy_value(&Value::Array(values))?))
}

fn structured_content(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    optional(
        map(field(value(arguments, 0)?, "protocol_result")?)?.get("structuredContent"),
        meter,
    )
}

fn candidates(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    Ok(V::Present(meter.copy_value(candidate_list(arguments)?)?))
}

fn candidate_list(arguments: &[A]) -> Result<&Value, E> {
    field(field(value(arguments, 0)?, "extraction")?, "candidates")
}

fn data(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    optional(map(value(arguments, 0)?)?.get("data"), meter)
}

fn validation(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    Ok(V::Present(
        meter.copy_value(field(value(arguments, 0)?, "validation")?)?,
    ))
}

fn select_candidate(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let requested = text(value(arguments, 1)?)?;
    let candidates = array(candidate_list(arguments)?)?;
    meter.visit(candidates.len() as u64)?;
    find_candidate(candidates, requested, meter)
}

fn find_candidate(
    candidates: &[Value],
    requested: &str,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    for candidate in candidates {
        let id = text(field(candidate, "id")?)?;
        meter.charge(id.len().saturating_add(requested.len()) as u64)?;
        if id == requested {
            return Ok(V::Present(meter.copy_value(field(candidate, "value")?)?));
        }
    }
    Ok(V::Absent)
}

fn parse_json(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let input = text(value(arguments, 0)?)?;
    meter.charge((input.len() as u64).saturating_mul(8))?;
    let document = JsonDocument::new(input.as_bytes(), meter.program_limits())?;
    Ok(V::Present(meter.copy_value(document.value())?))
}

fn json_at(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let input = value(arguments, 0)?;
    let pointer = text(value(arguments, 1)?)?;
    let pointer = charged_pointer(pointer, meter)?;
    match pointer.resolve_value(input) {
        Ok(value) => Ok(V::Present(meter.copy_value(value)?)),
        Err(htlk_executable::JsonPointerError::MissingTarget { .. }) => Ok(V::Absent),
        Err(error) => Err(error.into()),
    }
}

fn charged_pointer(pointer: &str, meter: &mut EvaluationMeter<'_>) -> Result<JsonPointer, E> {
    let levels = (usize::BITS - meter.codec_limits().max_document_bytes.leading_zeros()).max(1);
    meter.charge(
        (pointer.len() as u64)
            .saturating_add(1)
            .saturating_mul(u64::from(levels)),
    )?;
    let pointer = JsonPointer::new(pointer, meter.program_limits())?;
    meter.visit(pointer.tokens().len() as u64)?;
    Ok(pointer)
}

fn checked(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    // The checked registry enforces the concrete expected generic return type.
    Ok(V::Present(meter.copy_value(value(arguments, 0)?)?))
}
