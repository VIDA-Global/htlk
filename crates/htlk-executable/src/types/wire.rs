use super::{BuiltinType, Port, TypeContext, TypeError, ValueType, ValueTypeKind};
use crate::Identifier;
use crate::cbor::{Limits, Map, Value};
use crate::digest::Digest;
use crate::record_accounting::RecordAccounting;
use std::fmt::Write as _;
fn allocation(_: std::collections::TryReserveError) -> TypeError {
    TypeError::AllocationFailed
}
fn push<T>(values: &mut Vec<T>, value: T) -> Result<(), TypeError> {
    values.try_reserve(1).map_err(allocation)?;
    values.push(value);
    Ok(())
}
fn owned(text: &str) -> Result<String, TypeError> {
    let mut result = String::new();
    result.try_reserve_exact(text.len()).map_err(allocation)?;
    result.push_str(text);
    Ok(result)
}
fn signature(context: TypeContext, tag: &'static str) -> Result<(), TypeError> {
    if context == TypeContext::Value {
        Err(TypeError::SignatureOnly(tag))
    } else {
        Ok(())
    }
}

// Conversion accounts for the actual CBOR subset used by type records (text,
// arrays, maps, and booleans) BEFORE cloning strings or growing collections.
// This is not execution-budget accounting. The final encoder still owns bytes.
struct Builder<'a> {
    accounting: RecordAccounting<'a>,
    context: TypeContext,
}

impl<'a> Builder<'a> {
    fn new(context: TypeContext, limits: &'a Limits) -> Result<Self, TypeError> {
        Ok(Self {
            accounting: RecordAccounting::new(limits)?,
            context,
        })
    }
    fn collection(&mut self, len: usize, depth: usize) -> Result<(), TypeError> {
        Ok(self.accounting.collection(len, depth)?)
    }
    fn string(&mut self, text: &str, depth: usize) -> Result<String, TypeError> {
        self.accounting.text(text, depth)?;
        owned(text)
    }
    fn text(&mut self, text: &str, depth: usize) -> Result<Value, TypeError> {
        Ok(Value::Text(self.string(text, depth)?))
    }
    fn tagged(&mut self, tag: &str, len: usize, depth: usize) -> Result<Vec<Value>, TypeError> {
        self.collection(len, depth)?;
        let mut values = Vec::new();
        push(&mut values, self.text(tag, depth + 1)?)?;
        Ok(values)
    }
    fn port(&mut self, port: &Port, depth: usize) -> Result<Value, TypeError> {
        self.collection(2, depth)?;
        let ty_key = self.string("type", depth + 1)?;
        let ty = self.ty(&port.value_type.kind, depth + 1)?;
        let required_key = self.string("required", depth + 1)?;
        self.accounting.boolean(depth + 1)?;
        Ok(Value::Map(Map::try_from_entries([
            (ty_key, ty),
            (required_key, Value::Bool(port.required)),
        ])?))
    }
    fn ty(&mut self, kind: &ValueTypeKind, depth: usize) -> Result<Value, TypeError> {
        use ValueTypeKind as K;
        match kind {
            K::Builtin(builtin) => self.text(builtin.as_str(), depth),

            K::List(child) => self.container("list", child, depth),
            K::Map(child) => self.container("map", child, depth),
            K::Record(fields) => self.record(fields, depth),
            K::Union(members) => self.union(members, depth),
            K::Enum(members) => self.enumeration(members, depth),

            K::Schema(digest) => self.schema(digest, depth),
            K::Var(name) => self.variable(name, depth),
            K::Function {
                parameters,
                returns,
            } => self.function(parameters, returns, depth),
        }
    }

    fn container(
        &mut self,
        tag: &str,
        child: &ValueType,
        depth: usize,
    ) -> Result<Value, TypeError> {
        let mut values = self.tagged(tag, 2, depth)?;
        push(&mut values, self.ty(&child.kind, depth + 1)?)?;
        Ok(Value::Array(values))
    }

    fn schema(&mut self, digest: &Digest, depth: usize) -> Result<Value, TypeError> {
        let mut values = self.tagged("schema", 2, depth)?;
        let mut text = String::new();
        text.try_reserve_exact(71).map_err(allocation)?;
        write!(&mut text, "{digest}").expect("String formatting cannot fail");
        push(&mut values, self.text(&text, depth + 1)?)?;
        Ok(Value::Array(values))
    }

    fn variable(&mut self, name: &Identifier, depth: usize) -> Result<Value, TypeError> {
        signature(self.context, "var")?;
        let mut values = self.tagged("var", 2, depth)?;
        push(&mut values, self.text(name.as_str(), depth + 1)?)?;
        Ok(Value::Array(values))
    }

    // Separate collection branches keep the recursive dispatch frame small.
    #[inline(never)]
    fn record(&mut self, fields: &[(String, Port)], depth: usize) -> Result<Value, TypeError> {
        let mut values = self.tagged("record", 2, depth)?;
        self.collection(fields.len(), depth + 1)?;
        let mut entries = Vec::new();
        for (name, port) in fields {
            let key = self.string(name, depth + 2)?;
            let value = self.port(port, depth + 2)?;
            push(&mut entries, (key, value))?;
        }
        push(&mut values, Value::Map(Map::try_from_entries(entries)?))?;
        Ok(Value::Array(values))
    }

    #[inline(never)]
    fn union(&mut self, members: &[ValueType], depth: usize) -> Result<Value, TypeError> {
        let mut values = self.tagged("union", 2, depth)?;
        self.collection(members.len(), depth + 1)?;
        let mut children = Vec::new();
        for member in members {
            push(&mut children, self.ty(&member.kind, depth + 2)?)?;
        }
        push(&mut values, Value::Array(children))?;
        Ok(Value::Array(values))
    }

    #[inline(never)]
    fn enumeration(&mut self, members: &[String], depth: usize) -> Result<Value, TypeError> {
        let mut values = self.tagged("enum", 2, depth)?;
        self.collection(members.len(), depth + 1)?;
        let mut children = Vec::new();
        for member in members {
            push(&mut children, self.text(member, depth + 2)?)?;
        }
        push(&mut values, Value::Array(children))?;
        Ok(Value::Array(values))
    }

    #[inline(never)]
    fn function(
        &mut self,
        parameters: &[Port],
        returns: &Port,
        depth: usize,
    ) -> Result<Value, TypeError> {
        signature(self.context, "function")?;
        let mut values = self.tagged("function", 3, depth)?;
        self.collection(parameters.len(), depth + 1)?;
        let mut params = Vec::new();
        for port in parameters {
            push(&mut params, self.port(port, depth + 2)?)?;
        }
        push(&mut values, Value::Array(params))?;
        push(&mut values, self.port(returns, depth + 1)?)?;
        Ok(Value::Array(values))
    }
}

pub(super) fn type_value(
    kind: &ValueTypeKind,
    context: TypeContext,
    limits: &Limits,
) -> Result<Value, TypeError> {
    Builder::new(context, limits)?.ty(kind, 0)
}
pub(super) fn port_value(
    port: &Port,
    context: TypeContext,
    limits: &Limits,
) -> Result<Value, TypeError> {
    Builder::new(context, limits)?.port(port, 0)
}

fn array<'a>(value: &'a Value, site: &'static str) -> Result<&'a [Value], TypeError> {
    match value {
        Value::Array(items) => Ok(items),
        _ => Err(TypeError::InvalidShape(site)),
    }
}
fn text<'a>(value: &'a Value, site: &'static str) -> Result<&'a str, TypeError> {
    match value {
        Value::Text(text) => Ok(text),
        _ => Err(TypeError::InvalidShape(site)),
    }
}

// The public entry points bound raw CBOR before reaching these recursive parsers.
pub(super) fn parse_port(
    value: &Value,
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<Port, TypeError> {
    let Value::Map(map) = value else {
        return Err(TypeError::InvalidShape("port record"));
    };
    if map
        .iter()
        .any(|(key, _)| key != "type" && key != "required")
    {
        return Err(TypeError::UnknownPortField);
    }
    for field in ["required", "type"] {
        if map.get(field).is_none() {
            return Err(TypeError::MissingPortField(field));
        }
    }
    let Some(Value::Bool(required)) = map.get("required") else {
        return Err(TypeError::InvalidShape("required boolean"));
    };
    let ty = parse_type(
        map.get("type").expect("field checked above"),
        context,
        limits,
        normalize,
    )?;
    Ok(Port::new(ty, *required))
}

pub(super) fn parse_type(
    value: &Value,
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<ValueType, TypeError> {
    if let Value::Text(name) = value {
        return Ok(ValueType::builtin(BuiltinType::parse(name)?));
    }
    let values = array(value, "type")?;

    let tag = constructor(values)?;
    let kind = parse_constructor(tag, values, context, limits, normalize)?;
    Ok(ValueType { kind })
}
fn constructor(values: &[Value]) -> Result<&str, TypeError> {
    let Some(first) = values.first() else {
        return Err(TypeError::InvalidShape("type constructor"));
    };
    let tag = text(first, "type constructor")?;
    let expected = match tag {
        "list" | "map" | "record" | "union" | "enum" | "schema" | "var" => 2,
        "function" => 3,
        _ => return Err(TypeError::UnknownConstructor),
    };
    if values.len() != expected {
        return Err(TypeError::InvalidShape("constructor arity"));
    }

    Ok(tag)
}
fn parse_constructor(
    tag: &str,
    values: &[Value],
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<ValueTypeKind, TypeError> {
    match tag {
        "list" | "map" => parse_container(tag, &values[1], context, limits, normalize),
        "record" => parse_record(&values[1], context, limits, normalize),
        "enum" => parse_enum(&values[1], normalize),
        "union" => parse_union(&values[1], context, limits, normalize),
        "schema" => text(&values[1], "schema digest")?
            .parse::<Digest>()
            .map(ValueTypeKind::Schema)
            .map_err(TypeError::Digest),
        "var" => parse_variable(&values[1], context),
        "function" => parse_function(&values[1], &values[2], context, limits, normalize),
        _ => Err(TypeError::UnknownConstructor),
    }
}
fn parse_container(
    tag: &str,
    value: &Value,
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<ValueTypeKind, TypeError> {
    let child = Box::new(parse_type(value, context, limits, normalize)?);
    Ok(if tag == "list" {
        ValueTypeKind::List(child)
    } else {
        ValueTypeKind::Map(child)
    })
}
fn parse_variable(value: &Value, context: TypeContext) -> Result<ValueTypeKind, TypeError> {
    signature(context, "var")?;
    Identifier::try_from(text(value, "type variable")?)
        .map(ValueTypeKind::Var)
        .map_err(TypeError::Identifier)
}
// Keep branch-local collection/sort temporaries out of the recursive dispatch
// frame, including in optimized builds.
#[inline(never)]
fn parse_record(
    value: &Value,
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<ValueTypeKind, TypeError> {
    let Value::Map(fields) = value else {
        return Err(TypeError::InvalidShape("record fields"));
    };
    let mut ports = Vec::new();
    for (name, port) in fields.iter() {
        push(
            &mut ports,
            (owned(name)?, parse_port(port, context, limits, normalize)?),
        )?;
    }
    Ok(ValueTypeKind::Record(ports))
}

#[inline(never)]
fn parse_enum(value: &Value, normalize: bool) -> Result<ValueTypeKind, TypeError> {
    let items = array(value, "enum members")?;
    if items.is_empty() {
        return Err(TypeError::EmptyEnum);
    }
    let mut members = Vec::new();
    for item in items {
        push(&mut members, owned(text(item, "enum member")?)?)?;
    }

    check_enum_order(&mut members, normalize)?;
    Ok(ValueTypeKind::Enum(members))
}
fn check_enum_order(members: &mut [String], normalize: bool) -> Result<(), TypeError> {
    if normalize {
        members.sort_unstable();
    }
    for pair in members.windows(2) {
        if pair[0] == pair[1] {
            return Err(TypeError::DuplicateEnumMember);
        }
        if pair[0] > pair[1] {
            return Err(TypeError::NonCanonical("enum UTF-8 ordering"));
        }
    }
    Ok(())
}

#[inline(never)]
fn parse_union(
    value: &Value,
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<ValueTypeKind, TypeError> {
    let mut members = Vec::new();
    for item in array(value, "union members")? {
        let member = parse_type(item, context, limits, normalize)?;
        if let ValueTypeKind::Union(mut children) = member.kind {
            if !normalize {
                return Err(TypeError::NonCanonical("nested union"));
            }
            members.try_reserve(children.len()).map_err(allocation)?;
            members.append(&mut children);
        } else {
            push(&mut members, member)?;
        }
    }

    canonical_union(members, context, limits, normalize)
}
fn canonical_union(
    members: Vec<ValueType>,
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<ValueTypeKind, TypeError> {
    let mut keyed = Vec::new();
    for member in members {
        let bytes = member.encode(context, limits)?;
        push(&mut keyed, (bytes, member))?;
    }
    if normalize {
        keyed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        keyed.dedup_by(|a, b| a.0 == b.0);
    } else if keyed.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        return Err(TypeError::NonCanonical(
            "union encoded-byte ordering/uniqueness",
        ));
    }
    if keyed.len() < 2 {
        return Err(TypeError::UnionCardinality);
    }
    let mut members = Vec::new();
    for (_, member) in keyed {
        push(&mut members, member)?;
    }
    Ok(ValueTypeKind::Union(members))
}

#[inline(never)]
fn parse_function(
    params: &Value,
    result: &Value,
    context: TypeContext,
    limits: &Limits,
    normalize: bool,
) -> Result<ValueTypeKind, TypeError> {
    signature(context, "function")?;
    let mut parameters = Vec::new();
    for value in array(params, "function parameters")? {
        push(
            &mut parameters,
            parse_port(value, context, limits, normalize)?,
        )?;
    }
    Ok(ValueTypeKind::Function {
        parameters,
        returns: Box::new(parse_port(result, context, limits, normalize)?),
    })
}
