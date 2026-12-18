//! Schema arguments are retrieval URIs of already admitted roots.
use super::support::*;
use htlk_executable::cbor::Map;
library!("htlk.schema","schema.rs",
    is_valid(json,string) -> boolean = |a,c,m| boolean(valid(value(a,0)?,text(a,1,m)?,c,m)?);
    matches_all(json,list_string) -> boolean = |a,c,m| matches(a,c,m,"all");
    matches_any(json,list_string) -> boolean = |a,c,m| matches(a,c,m,"any");
    matches_one(json,list_string) -> boolean = |a,c,m| matches(a,c,m,"one");
    validate(json,string) -> json = |a,c,m| diagnostics(a,c,m,"report");
    error_count(json,string) -> integer = |a,c,m| diagnostics(a,c,m,"count");
    errors(json,string) -> list_json = |a,c,m| diagnostics(a,c,m,"errors");
    invalid_paths(json,string) -> list_string = |a,c,m| diagnostics(a,c,m,"paths");
    missing_fields(json,string) -> list_string = |a,c,m| fields(a,c,m,"missing");
    has_required_fields(json,string) -> boolean = |a,c,m| fields(a,c,m,"required");
    has_extra_fields(json,string) -> boolean = |a,c,m| fields(a,c,m,"extra");
    matches_enum(json,list_json) -> boolean = |a,_,m| {m.inspect(value(a,1)?)?;boolean(array(a,1,m)?.contains(value(a,0)?))};
);

fn admitted<'a>(uri: &str, c: &'a Context<'_>, m: &mut Meter<'_>) -> Result<&'a Value, E> {
    let document = c
        .admitted_schemas()?
        .admitted_document(uri)
        .ok_or(E::InvalidProjection)?;
    m.charge(document.as_bytes().len() as u64)?;
    Ok(document.value())
}

pub(super) fn valid(x: &Value, uri: &str, c: &Context<'_>, m: &mut Meter<'_>) -> Result<bool, E> {
    admitted(uri, c, m)?;
    m.inspect(x)?;
    Ok(c.admitted_schemas()?
        .validate_value(uri, x, m.codec_limits())?)
}

fn matches(a: &[Arg], c: &Context<'_>, m: &mut Meter<'_>, mode: &str) -> Output {
    let mut hits = 0;
    for uri in array(a, 1, m)? {
        if matches_uri(a, uri, c, m)? {
            hits += 1;
            if mode == "any" {
                return boolean(true);
            }
            if mode == "one" && hits > 1 {
                return boolean(false);
            }
        } else if mode == "all" {
            return boolean(false);
        }
    }
    boolean(mode == "all" || hits == 1)
}

fn matches_uri(a: &[Arg], uri: &Value, c: &Context<'_>, m: &mut Meter<'_>) -> Result<bool, E> {
    valid(value(a, 0)?, as_text(uri)?, c, m)
}

fn diagnostics(a: &[Arg], c: &Context<'_>, m: &mut Meter<'_>, mode: &str) -> Output {
    let uri = text(a, 1, m)?;
    admitted(uri, c, m)?;
    let x = value(a, 0)?;
    m.inspect(x)?;
    let paths = c
        .admitted_schemas()?
        .validation_paths(uri, x, m.codec_limits())?;
    m.visit(paths.len() as u64)?;
    report(paths, m, mode)
}

fn report(paths: Vec<(String, String)>, m: &mut Meter<'_>, mode: &str) -> Output {
    if mode == "count" {
        return number(paths.len() as i64);
    }
    if mode == "paths" {
        return strings(paths.iter().map(|p| p.0.as_str()), m);
    }
    let mut errors = Items::default();
    let valid = paths.is_empty();
    for (instance, schema) in paths {
        errors.push(
            &Value::Map(Map::try_from_entries([
                ("instance".into(), Value::Text(instance)),
                ("schema".into(), Value::Text(schema)),
            ])?),
            m,
        )?;
    }
    if mode == "errors" {
        return errors.finish();
    }
    let V::Present(list) = errors.finish()? else {
        return Err(E::OperandType);
    };
    Ok(V::Present(Value::Map(Map::try_from_entries([
        ("valid".into(), Value::Bool(valid)),
        ("errors".into(), list),
    ])?)))
}

fn fields(a: &[Arg], c: &Context<'_>, m: &mut Meter<'_>, mode: &str) -> Output {
    let schema = object(admitted(text(a, 1, m)?, c, m)?)?;
    let data = object(value(a, 0)?)?;
    m.visit(data.len() as u64)?;
    if mode == "extra" {
        let props = schema.get("properties").map(object).transpose()?;
        return boolean(
            data.iter()
                .any(|(key, _)| props.is_none_or(|p| p.get(key).is_none())),
        );
    }
    required_fields(schema, data, m, mode)
}

fn required_fields(schema: &Map, data: &Map, m: &mut Meter<'_>, mode: &str) -> Output {
    let mut missing = Vec::new();
    if let Some(Value::Array(keys)) = schema.get("required") {
        m.visit(keys.len() as u64)?;
        for k in keys {
            let key = as_text(k)?;
            if data.get(key).is_none() {
                missing.push(key);
            }
        }
    }
    if mode == "required" {
        boolean(missing.is_empty())
    } else {
        strings(missing, m)
    }
}
