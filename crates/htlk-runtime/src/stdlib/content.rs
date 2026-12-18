//! Version two extends the legacy library without changing its pinned sources.
use super::support::*;
library!("htlk.mcp-content","content.rs",
    has_content(mcp) -> boolean = |a,_,m| boolean(!blocks(a,m)?.is_empty());
    has_text(mcp) -> boolean = |a,_,m| has(a,m,"text");
    has_image(mcp) -> boolean = |a,_,m| has(a,m,"image");
    has_audio(mcp) -> boolean = |a,_,m| has(a,m,"audio");
    has_resource(mcp) -> boolean = |a,_,m| has(a,m,"resource");
    has_resource_link(mcp) -> boolean = |a,_,m| has(a,m,"resource_link");
    has_kind(mcp,string) -> boolean = |a,_,m| {let key=text(a,1,m)?;has(a,m,key)};
    has_structured_content(mcp) -> boolean = |a,_,_| boolean(structured(a)?.is_some());
    has_data(mcp) -> boolean = |a,_,_| boolean(data(a)?.is_some());
    has_candidates(mcp) -> boolean = |a,_,_| boolean(candidate_count(a)?>0);
    content_count(mcp) -> integer = |a,_,m| number(blocks(a,m)?.len() as i64);
    text_count(mcp) -> integer = |a,_,m| number(texts(a,m)?.len() as i64);
    candidate_count(mcp) -> integer = |a,_,_| number(candidate_count(a)?);
    first_text(mcp) -> opt_string = |a,_,m| optional_text(texts(a,m)?.first().copied());
    last_text(mcp) -> opt_string = |a,_,m| optional_text(texts(a,m)?.last().copied());
    text_at(mcp,integer) -> opt_string = |a,_,m| optional_text(texts(a,m)?.get(index(a,1)?).copied());
    joined_text(mcp,string) -> string = |a,_,m| {
        let sep=text(a,1,m)?;
        let mut result=String::new();
        for (i,s) in texts(a,m)?.iter().enumerate(){if i>0{push(&mut result,sep,m)?;} push(&mut result,s,m)?;}
        string(result)
    };
    data_at(mcp,string) -> opt_json = |a,_,m| at(data(a)?,text(a,1,m)?,m);
    structured_at(mcp,string) -> opt_json = |a,_,m| at(structured(a)?,text(a,1,m)?,m);
    resource_uris(mcp) -> list_string = |a,_,m| fields(a,m,"uri");
    media_types(mcp) -> list_string = |a,_,m| fields(a,m,"mimeType");
);

fn structured(a: &[Arg]) -> Result<Option<&Value>, E> {
    Ok(object(field(value(a, 0)?, "protocol_result")?)?.get("structuredContent"))
}

fn data(a: &[Arg]) -> Result<Option<&Value>, E> {
    Ok(object(value(a, 0)?)?.get("data"))
}

fn at(x: Option<&Value>, p: &str, m: &mut Meter<'_>) -> Output {
    if let Some(x) = x {
        optional(pointer(x, p, m)?, m)
    } else {
        Ok(V::Absent)
    }
}

fn candidate_count(a: &[Arg]) -> Result<i64, E> {
    let Value::Array(xs) = field(field(value(a, 0)?, "extraction")?, "candidates")? else {
        return Err(E::OperandType);
    };
    Ok(xs.len() as i64)
}

fn blocks<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<&'a [Value], E> {
    let x = field(field(value(a, 0)?, "protocol_result")?, "content")?;
    let Value::Array(xs) = x else {
        return Err(E::OperandType);
    };
    m.visit(xs.len() as u64)?;
    Ok(xs)
}

fn has(a: &[Arg], m: &mut Meter<'_>, key: &str) -> Output {
    for x in blocks(a, m)? {
        if as_text(field(x, "type")?)? == key {
            return boolean(true);
        }
    }
    boolean(false)
}

fn texts<'a>(a: &'a [Arg], m: &mut Meter<'_>) -> Result<Vec<&'a str>, E> {
    let mut texts = Vec::new();
    for x in blocks(a, m)? {
        if as_text(field(x, "type")?)? == "text" {
            texts.push(as_text(field(x, "text")?)?);
        }
    }
    Ok(texts)
}

fn fields(a: &[Arg], m: &mut Meter<'_>, key: &str) -> Output {
    let mut values = Vec::new();
    for x in blocks(a, m)? {
        let block = if as_text(field(x, "type")?)? == "resource" {
            field(x, "resource")?
        } else {
            x
        };
        if let Some(v) = object(block)?.get(key) {
            values.push(as_text(v)?);
        }
    }
    strings(values, m)
}
