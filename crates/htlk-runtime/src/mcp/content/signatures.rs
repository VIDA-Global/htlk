//! Function signatures and implementations in manifest order.
use super::text_ops::{join_text, regex_capture, text_contains};
use super::*;
type Definition = (&'static str, Vec<Port>, Port, NativeFunctionImpl);

pub(super) fn functions(
    limits: &Limits,
) -> Result<Vec<(Identifier, FunctionSignature, NativeFunctionImpl)>, NativeRegistryError> {
    let mut result = Vec::new();
    for (name, parameters, returns, implementation) in
        accessors(limits)?.into_iter().chain(utilities(limits)?)
    {
        result.push((
            name.parse().expect("fixed function identifier"),
            FunctionSignature::new(vec![], parameters, returns, limits)?,
            implementation,
        ));
    }
    let json = Port::new(T::builtin(P::Json), true);
    let variable: Identifier = "t".parse().expect("fixed variable");
    let returns = Port::new(
        T::new(K::Var(variable.clone()), TypeContext::Signature, limits)
            .map_err(htlk_executable::MetadataError::from)?,
        true,
    );
    result.push((
        "checked".parse().expect("fixed function identifier"),
        FunctionSignature::new(vec![variable], vec![json], returns, limits)?,
        checked,
    ));
    Ok(result)
}

fn list(kind: P, limits: &Limits) -> Result<T, htlk_executable::MetadataError> {
    T::new(
        K::List(Box::new(T::builtin(kind))),
        TypeContext::Signature,
        limits,
    )
    .map_err(htlk_executable::MetadataError::from)
}

fn accessors(limits: &Limits) -> Result<[Definition; 7], NativeRegistryError> {
    let port = |kind, required| Port::new(T::builtin(kind), required);
    let mcp = port(P::McpToolResult, true);
    let json = port(P::Json, true);
    let string = port(P::String, true);
    Ok([
        (
            "text_blocks",
            vec![mcp.clone()],
            Port::new(list(P::String, limits)?, true),
            text_blocks as NativeFunctionImpl,
        ),
        (
            "content_kinds",
            vec![mcp.clone()],
            Port::new(list(P::String, limits)?, true),
            content_kinds as NativeFunctionImpl,
        ),
        (
            "structured_content",
            vec![mcp.clone()],
            port(P::Json, false),
            structured_content as NativeFunctionImpl,
        ),
        (
            "candidates",
            vec![mcp.clone()],
            Port::new(list(P::Json, limits)?, true),
            candidates as NativeFunctionImpl,
        ),
        (
            "data",
            vec![mcp.clone()],
            port(P::Json, false),
            data as NativeFunctionImpl,
        ),
        (
            "validation",
            vec![mcp.clone()],
            json.clone(),
            validation as NativeFunctionImpl,
        ),
        (
            "select_candidate",
            vec![mcp, string.clone()],
            port(P::Json, false),
            select_candidate as NativeFunctionImpl,
        ),
    ])
}

fn utilities(limits: &Limits) -> Result<[Definition; 5], NativeRegistryError> {
    let port = |kind, required| Port::new(T::builtin(kind), required);
    let json = port(P::Json, true);
    let string = port(P::String, true);
    Ok([
        (
            "parse_json",
            vec![string.clone()],
            json.clone(),
            parse_json as NativeFunctionImpl,
        ),
        (
            "json_at",
            vec![json.clone(), string.clone()],
            port(P::Json, false),
            json_at as NativeFunctionImpl,
        ),
        (
            "join_text",
            vec![Port::new(list(P::String, limits)?, true), string.clone()],
            string.clone(),
            join_text as NativeFunctionImpl,
        ),
        (
            "text_contains",
            vec![string.clone(), string.clone()],
            port(P::Boolean, true),
            text_contains as NativeFunctionImpl,
        ),
        (
            "regex_capture",
            vec![string, port(P::Regex, true), port(P::Integer, true)],
            port(P::String, false),
            regex_capture as NativeFunctionImpl,
        ),
    ])
}
