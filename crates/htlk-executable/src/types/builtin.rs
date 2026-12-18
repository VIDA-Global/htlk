//! Record projections of the language-defined structured types.
use super::{BuiltinType, Port, TypeContext, TypeError, ValueType, ValueTypeKind};
use crate::cbor::Limits;

/// Returns the canonical record shape of a structured built-in type.
///
/// # Errors
/// Returns type construction or codec limits for the expanded declaration.
pub fn builtin_record_type(
    builtin: BuiltinType,
    limits: &Limits,
) -> Result<Option<ValueType>, TypeError> {
    use BuiltinType as P;
    use ValueTypeKind as K;
    let make = |kind| ValueType::new(kind, TypeContext::Value, limits);
    let string = || Port::new(ValueType::builtin(P::String), true);
    let fields = match builtin {
        P::McpToolResult => return tool_result_type(limits).map(Some),
        P::Error => vec![("code".into(), string()), ("message".into(), string())],
        P::Regex => vec![("pattern".into(), string()), ("flags".into(), string())],

        P::McpResourceResult => resource_fields(limits)?,
        P::McpPromptResult => prompt_fields(limits)?,
        _ => return Ok(None),
    };
    make(K::Record(fields)).map(Some)
}

fn resource_fields(limits: &Limits) -> Result<Vec<(String, Port)>, TypeError> {
    use BuiltinType as P;
    use ValueTypeKind as K;
    let make = |kind| ValueType::new(kind, TypeContext::Value, limits);
    let string = || Port::new(ValueType::builtin(P::String), true);
    let mut variants = Vec::new();
    for (kind, field, ty) in [("text", "text", P::String), ("bytes", "data", P::Bytes)] {
        let tag = make(K::Enum(vec![kind.into()]))?;
        variants.push(make(K::Record(vec![
            ("kind".into(), Port::new(tag, true)),
            ("uri".into(), string()),
            (
                "mime_type".into(),
                Port::new(ValueType::builtin(P::String), false),
            ),
            (field.into(), Port::new(ValueType::builtin(ty), true)),
        ]))?);
    }
    let contents = make(K::List(Box::new(make(K::Union(variants))?)))?;
    Ok(vec![
        ("server_identity".into(), string()),
        ("descriptor_digest".into(), string()),
        ("requested_uri".into(), string()),
        ("contents".into(), Port::new(contents, true)),
    ])
}

fn prompt_fields(limits: &Limits) -> Result<Vec<(String, Port)>, TypeError> {
    use BuiltinType as P;
    use ValueTypeKind as K;
    let make = |kind| ValueType::new(kind, TypeContext::Value, limits);
    let role = make(K::Enum(vec!["user".into(), "assistant".into()]))?;
    let message = make(K::Record(vec![
        ("role".into(), Port::new(role, true)),
        (
            "content".into(),
            Port::new(ValueType::builtin(P::Json), true),
        ),
    ]))?;
    let messages = make(K::List(Box::new(message)))?;
    let meta = make(K::Map(Box::new(ValueType::builtin(P::Json))))?;
    Ok(vec![
        ("messages".into(), Port::new(messages, true)),
        (
            "description".into(),
            Port::new(ValueType::builtin(P::String), false),
        ),
        ("_meta".into(), Port::new(meta, false)),
    ])
}

fn candidate_type(limits: &Limits) -> Result<ValueType, TypeError> {
    use ValueTypeKind as K;
    let make = |kind| ValueType::new(kind, TypeContext::Value, limits);
    let string = |required| Port::new(ValueType::builtin(BuiltinType::String), required);
    let integer = || Port::new(ValueType::builtin(BuiltinType::Integer), false);
    let json = |required| Port::new(ValueType::builtin(BuiltinType::Json), required);
    let enumeration = |values: &[&str]| {
        make(K::Enum(
            values.iter().map(|value| (*value).into()).collect(),
        ))
    };
    let source = make(K::Record(vec![
        (
            "origin".into(),
            Port::new(enumeration(&["structured_content", "text"])?, true),
        ),
        (
            "method".into(),
            Port::new(
                enumeration(&["structured_content", "whole_block", "fence", "embedded"])?,
                true,
            ),
        ),
        ("content_block_index".into(), integer()),
        ("byte_start".into(), integer()),
        ("byte_end".into(), integer()),
    ]))?;
    make(K::Record(vec![
        ("id".into(), string(true)),
        ("value".into(), json(true)),
        (
            "sources".into(),
            Port::new(make(K::List(Box::new(source)))?, true),
        ),
        (
            "validation".into(),
            Port::new(enumeration(&["parsed"])?, true),
        ),
    ]))
}

fn tool_result_type(limits: &Limits) -> Result<ValueType, TypeError> {
    use ValueTypeKind as K;
    let make = |kind| ValueType::new(kind, TypeContext::Value, limits);
    let string = |required| Port::new(ValueType::builtin(BuiltinType::String), required);
    let json = |required| Port::new(ValueType::builtin(BuiltinType::Json), required);
    let enumeration = |values: &[&str]| {
        make(K::Enum(
            values.iter().map(|value| (*value).into()).collect(),
        ))
    };

    let candidate = candidate_type(limits)?;
    let extraction = make(K::Record(vec![
        (
            "status".into(),
            Port::new(
                enumeration(&["selected", "none", "ambiguous", "exhausted"])?,
                true,
            ),
        ),
        (
            "candidates".into(),
            Port::new(make(K::List(Box::new(candidate)))?, true),
        ),
        ("selected_candidate_id".into(), string(false)),
        ("exhausted_limit".into(), string(false)),
    ]))?;
    let assessment = make(K::Record(vec![
        (
            "status".into(),
            Port::new(
                enumeration(&["not_configured", "valid", "missing", "invalid"])?,
                true,
            ),
        ),
        ("schema".into(), string(false)),
        (
            "mode".into(),
            Port::new(enumeration(&["enforce", "report", "observe"])?, false),
        ),
    ]))?;
    let validation = make(K::Record(vec![
        (
            "declared_schema".into(),
            Port::new(assessment.clone(), true),
        ),
        (
            "inferred_schema".into(),
            Port::new(assessment.clone(), true),
        ),
        ("application_schema".into(), Port::new(assessment, true)),
    ]))?;
    make(K::Record(vec![
        ("protocol_result".into(), json(true)),
        ("extraction".into(), Port::new(extraction, true)),
        ("data".into(), json(false)),
        ("validation".into(), Port::new(validation, true)),
    ]))
}
