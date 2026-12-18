use super::support::*;
use htlk_executable::{JsonDocument, JsonError, JsonPointer, cbor::Map};
use std::collections::BTreeMap;
library!("htlk.json","json.rs",
    parse_json(string) -> json = |a,_,m| parse(a,m,"required");
    try_parse(string) -> opt_json = |a,_,m| parse(a,m,"optional");
    is_valid(string) -> boolean = |a,_,m| parse(a,m,"valid");
    stringify(json) -> string = serialize;
    canonicalize(json) -> string = serialize;
    json_at(json,string) -> opt_json = |a,_,m| optional(pointer(value(a,0)?,text(a,1,m)?,m)?,m);
    has_pointer(json,string) -> boolean = |a,_,m| boolean(pointer(value(a,0)?,text(a,1,m)?,m)?.is_some());
    checked(json) -> t = |a,_,m| optional(Some(value(a,0)?),m);
    is_object(json) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Map(_)));
    is_array(json) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Array(_)));
    is_integer(json) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Integer(_)));
    is_number(json) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Integer(_)|Value::Float(_)));
    is_boolean(json) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Bool(_)));
    is_string(json) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Text(_)));
    is_null(json) -> boolean = |a,_,_| boolean(matches!(value(a,0)?,Value::Null));
    type_of(json) -> string = |a,_,_| string(match kind(value(a,0)?){"list"=>"array","map"=>"object","float"=>"number",k=>k});
    keys(json) -> list_string = |a,_,m| strings(ordered(value(a,0)?,m)?.into_keys(),m);
    values(json) -> list_json = |a,_,m| collect(ordered(value(a,0)?,m)?.into_values(),m);
    size(json) -> integer = |a,_,_| number(match value(a,0)?{Value::Array(x)=>x.len(),Value::Map(x)=>x.len(),_=>return Err(E::OperandType)} as i64);
    depth(json) -> integer = |a,_,m| {m.inspect(value(a,0)?)?;number(depth(value(a,0)?))};
    equals(json,json) -> boolean = |a,_,m| {m.inspect(value(a,0)?)?;boolean(value(a,0)?==value(a,1)?)};
    contains(json,json) -> boolean = |a,_,m| {m.inspect(value(a,0)?)?;m.inspect(value(a,1)?)?;boolean(contains(value(a,0)?,value(a,1)?))};
    merge(json,json) -> json = |a,_,m| {
        let mut map=ordered(value(a,0)?,m)?;
        map.extend(ordered(value(a,1)?,m)?);
        Ok(V::Present(Value::Map(Map::try_from_entries(map.into_iter().map(|(k,v)|(k.into(),v.clone())))?)))
    };
    merge_patch(json,json) -> json = |a,_,m| {
        let x=m.copy_value(value(a,0)?)?;
        m.inspect(value(a,1)?)?;
        Ok(V::Present(merge(x,value(a,1)?,m)?))
    };
    remove(json,string) -> json = |a,_,m| modify(a,m,false);
    set(json,string,json) -> json = |a,_,m| modify(a,m,true);
    diff(json,json) -> json = diff;
    apply_patch(json,json) -> json = patch;
);

fn parse(a: &[Arg], m: &mut Meter<'_>, mode: &str) -> Output {
    let s = text(a, 0, m)?;
    m.charge((s.len() as u64).saturating_mul(8))?;
    match JsonDocument::new(s.as_bytes(), m.codec_limits()) {
        Ok(_) if mode == "valid" => boolean(true),
        Ok(doc) => optional(Some(doc.value()), m),
        Err(
            JsonError::Syntax { .. } | JsonError::DuplicateKey { .. } | JsonError::UnsafeNumber,
        ) if mode != "required" => {
            if mode == "valid" {
                boolean(false)
            } else {
                Ok(V::Absent)
            }
        },
        Err(e) => Err(e.into()),
    }
}

fn serialize(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let x = value(a, 0)?;
    m.inspect(x)?;
    let doc = JsonDocument::from_value(x, m.codec_limits())?;
    bounded(doc.as_bytes().len(), m)?;
    string(std::str::from_utf8(doc.as_bytes()).map_err(|_| E::OperandType)?)
}

fn ordered<'a>(x: &'a Value, m: &mut Meter<'_>) -> Result<BTreeMap<&'a str, &'a Value>, E> {
    m.inspect(x)?;
    let map = object(x)?;
    m.visit(map.len() as u64)?;
    Ok(map.iter().collect())
}

fn depth(x: &Value) -> i64 {
    match x {
        Value::Array(xs) => 1 + xs.iter().map(depth).max().unwrap_or(0),
        Value::Map(map) => 1 + map.iter().map(|(_, v)| depth(v)).max().unwrap_or(0),
        _ => 0,
    }
}

fn contains(x: &Value, fragment: &Value) -> bool {
    match (x, fragment) {
        (Value::Map(map), Value::Map(f)) => f
            .iter()
            .all(|(k, v)| map.get(k).is_some_and(|item| contains(item, v))),
        _ => x == fragment,
    }
}

fn owned(x: &Map) -> BTreeMap<String, Value> {
    x.iter().map(|(k, v)| (k.to_owned(), v.clone())).collect()
}

fn merge(x: Value, p: &Value, m: &mut Meter<'_>) -> Result<Value, E> {
    let Value::Map(changes) = p else {
        return m.copy_value(p);
    };
    let mut map = if let Value::Map(xs) = &x {
        m.inspect(&x)?;
        owned(xs)
    } else {
        BTreeMap::new()
    };
    m.visit(changes.len() as u64)?;
    for (k, v) in changes.iter() {
        let old = map.remove(k).unwrap_or(Value::Null);
        if *v != Value::Null {
            map.insert(k.into(), merge(old, v, m)?);
        }
    }
    Ok(Value::Map(Map::try_from_entries(map)?))
}

fn diff(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    m.inspect(value(a, 0)?)?;
    let mut operations = vec![];
    if value(a, 0)? != value(a, 1)? {
        operations.push(Value::Map(Map::try_from_entries([
            ("op".into(), Value::Text("replace".into())),
            ("path".into(), Value::Text(String::new())),
            ("value".into(), m.copy_value(value(a, 1)?)?),
        ])?));
    }
    Ok(V::Present(Value::Array(operations)))
}

fn modify(a: &[Arg], m: &mut Meter<'_>, set: bool) -> Output {
    let x = m.copy_value(value(a, 0)?)?;
    let p = JsonPointer::new(text(a, 1, m)?, m.codec_limits())?;
    let v = if set {
        Some(m.copy_value(value(a, 2)?)?)
    } else {
        None
    };
    Ok(V::Present(edit(x, p.tokens(), v, false, m)?))
}

fn edit(
    x: Value,
    tokens: &[String],
    v: Option<Value>,
    insert: bool,
    m: &mut Meter<'_>,
) -> Result<Value, E> {
    let Some((key, more)) = tokens.split_first() else {
        return v.ok_or(E::InvalidProjection);
    };
    m.visit(1)?;
    match x {
        Value::Map(ref map) => {
            m.inspect(&x)?;
            edit_map(map, key, more, v, insert, m)
        },
        Value::Array(xs) => edit_array(xs, key, more, v, insert, m),
        _ => Err(E::InvalidProjection),
    }
}

fn edit_map(
    map: &Map,
    key: &str,
    more: &[String],
    v: Option<Value>,
    insert: bool,
    m: &mut Meter<'_>,
) -> Result<Value, E> {
    let mut xs = owned(map);
    let old = xs.remove(key);
    if more.is_empty() {
        if let Some(item) = v {
            xs.insert(key.to_owned(), item);
        } else {
            old.ok_or(E::InvalidProjection)?;
        }
    } else {
        xs.insert(
            key.to_owned(),
            edit(old.ok_or(E::InvalidProjection)?, more, v, insert, m)?,
        );
    }
    Ok(Value::Map(Map::try_from_entries(xs)?))
}

fn array_index(key: &str, insert: bool, len: usize) -> Result<usize, E> {
    if key == "-" && insert {
        Ok(len)
    } else {
        if !key.bytes().all(|b| b.is_ascii_digit()) || (key.len() > 1 && key.starts_with('0')) {
            return Err(E::InvalidProjection);
        }
        key.parse().map_err(|_| E::InvalidProjection)
    }
}

fn edit_array(
    mut xs: Vec<Value>,
    key: &str,
    more: &[String],
    v: Option<Value>,
    insert: bool,
    m: &mut Meter<'_>,
) -> Result<Value, E> {
    let i = array_index(key, insert, xs.len())?;
    if more.is_empty() && insert && i <= xs.len() {
        xs.insert(i, v.ok_or(E::InvalidProjection)?);
    } else if i >= xs.len() {
        return Err(E::InvalidProjection);
    } else if more.is_empty() && v.is_none() {
        xs.remove(i);
    } else {
        let item = std::mem::replace(&mut xs[i], Value::Null);
        xs[i] = edit(item, more, v, insert, m)?;
    }
    Ok(Value::Array(xs))
}

fn patch(a: &[Arg], _: &Context<'_>, m: &mut Meter<'_>) -> Output {
    let mut x = m.copy_value(value(a, 0)?)?;
    m.inspect(value(a, 1)?)?;
    for op in array(a, 1, m)? {
        x = apply(x, op, m)?;
        m.inspect(&x)?;
    }
    Ok(V::Present(x))
}

fn location(op: &Value, key: &str, m: &Meter<'_>) -> Result<JsonPointer, E> {
    Ok(JsonPointer::new(
        as_text(field(op, key)?)?,
        m.codec_limits(),
    )?)
}

fn apply(x: Value, op: &Value, m: &mut Meter<'_>) -> Result<Value, E> {
    let action = as_text(field(op, "op")?)?;
    let path = location(op, "path", m)?;
    match action {
        "remove" => edit(x, path.tokens(), None, false, m),
        "replace" | "add" => put(x, &path, op, action == "add", m),
        "test" => test_value(x, &path, op),
        "move" | "copy" => transfer(x, &path, op, action == "move", m),
        _ => Err(E::OperandType),
    }
}

fn put(
    x: Value,
    path: &JsonPointer,
    op: &Value,
    insert: bool,
    m: &mut Meter<'_>,
) -> Result<Value, E> {
    if !insert {
        path.resolve_value(&x)?;
    }
    let item = m.copy_value(field(op, "value")?)?;
    edit(x, path.tokens(), Some(item), insert, m)
}

fn test_value(x: Value, path: &JsonPointer, op: &Value) -> Result<Value, E> {
    if path.resolve_value(&x)? != field(op, "value")? {
        return Err(E::InvalidProjection);
    }
    Ok(x)
}

fn transfer(
    mut x: Value,
    path: &JsonPointer,
    op: &Value,
    remove: bool,
    m: &mut Meter<'_>,
) -> Result<Value, E> {
    let from = location(op, "from", m)?;
    let item = m.copy_value(from.resolve_value(&x)?)?;
    if remove {
        if path == &from {
            return Ok(x);
        }
        if path.tokens().starts_with(from.tokens()) {
            return Err(E::InvalidProjection);
        }
        x = edit(x, from.tokens(), None, false, m)?;
    }
    edit(x, path.tokens(), Some(item), true, m)
}
