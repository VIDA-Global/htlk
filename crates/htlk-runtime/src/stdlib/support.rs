//! Shared checked signature construction, source framing and native argument adapters.
pub(super) use crate::{
    EvaluationArgument as Arg, EvaluationError as E, EvaluationMeter as Meter,
    EvaluationValue as V, NativeCallContext as Context,
};
use crate::{NativeFunction, NativeFunctionImpl, NativeRegistry, NativeRegistryError as Error};
pub(super) use htlk_executable::cbor::Value;
use htlk_executable::{
    BuiltinType as P, FunctionSignature, Identifier, Library, MetadataError, Port, TypeContext,
    ValueType as T, ValueTypeKind as K, cbor::Limits, digest::Digest,
};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Output = Result<V, E>;

pub(super) fn percent_encode(s: &str, m: &mut Meter<'_>) -> Output {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b))
        } else {
            push(&mut out, &format!("%{b:02X}"), m)?;
        }
    }
    bounded(out.len(), m)?;
    string(out)
}

pub(super) fn percent_decode(s: &str) -> Result<String, E> {
    let mut bytes = s.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|b| char::from(b).to_digit(16))
                    .ok_or(E::OperandType)
            };
            out.push((digit()? * 16 + digit()?) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).map_err(|_| E::OperandType)
}

pub(super) fn object(x: &Value) -> Result<&htlk_executable::cbor::Map, E> {
    match x {
        Value::Map(map) => Ok(map),
        _ => Err(E::OperandType),
    }
}

pub(super) fn field<'a>(x: &'a Value, k: &str) -> Result<&'a Value, E> {
    object(x)?.get(k).ok_or(E::InvalidProjection)
}

pub(super) fn pointer<'a>(
    x: &'a Value,
    p: &str,
    m: &mut Meter<'_>,
) -> Result<Option<&'a Value>, E> {
    m.charge((p.len() as u64 + 1).saturating_mul(32))?;
    let pointer = htlk_executable::JsonPointer::new(p, m.program_limits())?;
    m.visit(pointer.tokens().len() as u64)?;
    match pointer.resolve_value(x) {
        Ok(v) => Ok(Some(v)),
        Err(htlk_executable::JsonPointerError::MissingTarget { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn optional_text(x: Option<&str>) -> Output {
    x.map_or(Ok(V::Absent), string)
}

pub(super) fn strings<'a>(xs: impl IntoIterator<Item = &'a str>, m: &mut Meter<'_>) -> Output {
    let mut out = Items::default();
    for x in xs {
        m.visit(1)?;
        out.push(&Value::Text(x.into()), m)?;
    }
    out.finish()
}

pub(super) fn as_text(x: &Value) -> Result<&str, E> {
    if let Value::Text(s) = x {
        Ok(s)
    } else {
        Err(E::OperandType)
    }
}

pub(super) fn push(out: &mut String, s: &str, m: &mut Meter<'_>) -> Result<(), E> {
    if out.len().saturating_add(s.len()) >= m.codec_limits().max_document_bytes {
        return Err(E::Limit("text bytes"));
    }
    m.charge(s.len() as u64)?;
    out.try_reserve(s.len()).map_err(|_| E::AllocationFailed)?;
    out.push_str(s);
    Ok(())
}

pub(super) fn float(x: f64) -> Output {
    Ok(V::Present(Value::Float(
        htlk_executable::cbor::FiniteFloat::new(x).map_err(|_| E::OperandType)?,
    )))
}

pub(super) fn bytes<'a>(a: &'a [Arg], i: usize, m: &mut Meter<'_>) -> Result<&'a [u8], E> {
    match value(a, i)? {
        Value::Bytes(x) => {
            m.charge(x.len() as u64)?;
            Ok(x)
        },
        _ => Err(E::OperandType),
    }
}

pub(super) fn bounded(n: usize, m: &mut Meter<'_>) -> Result<(), E> {
    if n >= m.codec_limits().max_document_bytes {
        return Err(E::Limit("result bytes"));
    }
    m.charge(n as u64)
}

pub(super) fn truth(a: &[Arg], i: usize) -> Result<bool, E> {
    match value(a, i)? {
        Value::Bool(x) => Ok(*x),
        _ => Err(E::OperandType),
    }
}

pub(super) fn real(a: &[Arg], i: usize) -> Result<f64, E> {
    match value(a, i)? {
        Value::Float(x) => Ok(x.get()),
        _ => Err(E::OperandType),
    }
}

pub(super) fn text<'a>(a: &'a [Arg], i: usize, m: &mut Meter<'_>) -> Result<&'a str, E> {
    match value(a, i)? {
        Value::Text(x) => {
            m.charge(x.len() as u64)?;
            Ok(x)
        },
        _ => Err(E::OperandType),
    }
}

pub(super) fn string(s: impl Into<String>) -> Output {
    Ok(V::Present(Value::Text(s.into())))
}

pub(super) fn kind(x: &Value) -> &'static str {
    match x {
        Value::Bool(_) => "boolean",
        Value::Integer(_) => "integer",
        Value::Float(_) => "float",
        Value::Text(_) => "string",
        Value::Bytes(_) => "bytes",
        Value::Array(_) => "list",
        Value::Map(_) => "map",
        Value::Null => "null",
    }
}

pub(super) struct Definition {
    pub name: &'static str,
    pub inputs: &'static [&'static str],
    pub result: &'static str,
    pub implementation: NativeFunctionImpl,
}

// The vocabulary is internal, never parsed from a source program. Construct the
// same validated Port model for both compiler discovery and registry dispatch.
fn port(name: &str, vars: &mut BTreeSet<Identifier>, limits: &Limits) -> Result<Port, Error> {
    let (required, name) = name
        .strip_prefix("opt_")
        .map_or((true, name), |n| (false, n));
    let kind = signature_kind(name, vars, limits)?;
    Ok(Port::new(
        T::new(kind, TypeContext::Signature, limits).map_err(MetadataError::from)?,
        required,
    ))
}

fn signature_kind(
    name: &str,
    vars: &mut BTreeSet<Identifier>,
    limits: &Limits,
) -> Result<K, Error> {
    Ok(match name {
        "t" | "u" => {
            let id: Identifier = name.parse().expect("fixed variable");
            vars.insert(id.clone());
            K::Var(id)
        },
        "predicate" | "transform" => K::Function {
            parameters: vec![port("t", vars, limits)?],
            returns: Box::new(port(
                if name == "predicate" {
                    "boolean"
                } else {
                    "u"
                },
                vars,
                limits,
            )?),
        },
        "status" => K::Enum(
            ["succeeded", "failed", "skipped", "cancelled"]
                .map(String::from)
                .to_vec(),
        ),
        "error" => K::Union(vec![T::builtin(P::Error), T::builtin(P::Null)]),
        _ => composite(name, vars, limits)?,
    })
}

fn composite(name: &str, vars: &mut BTreeSet<Identifier>, limits: &Limits) -> Result<K, Error> {
    let fields = match name {
        "pair" => [("first", "t"), ("second", "u")],
        "entry" => [("key", "string"), ("value", "t")],
        "partition" => [("matching", "list_t"), ("other", "list_t")],
        other => return container_type(other, vars, limits),
    };
    Ok(K::Record(
        fields
            .into_iter()
            .map(|(key, ty)| Ok((key.into(), port(ty, vars, limits)?)))
            .collect::<Result<_, Error>>()?,
    ))
}

fn container_type(
    other: &str,
    vars: &mut BTreeSet<Identifier>,
    limits: &Limits,
) -> Result<K, Error> {
    let Some((container, child)) = other.split_once('_') else {
        return builtin(other);
    };
    let child = Box::new(port(child, vars, limits)?.value_type().clone());
    match container {
        "list" => Ok(K::List(child)),
        "map" => Ok(K::Map(child)),
        _ => Err(Error::FunctionCoverage),
    }
}

fn builtin(name: &str) -> Result<K, Error> {
    Ok(K::Builtin(match name {
        "integer" => P::Integer,
        "boolean" => P::Boolean,
        "string" => P::String,
        "float" => P::Float,
        "bytes" => P::Bytes,
        "json" => P::Json,
        "regex" => P::Regex,
        "mcp" => P::McpToolResult,
        _ => return Err(Error::FunctionCoverage),
    }))
}

fn signature(def: &Definition, limits: &Limits) -> Result<FunctionSignature, Error> {
    let mut vars = BTreeSet::new();
    let parameters = def
        .inputs
        .iter()
        .map(|p| port(p, &mut vars, limits))
        .collect::<Result<_, _>>()?;
    let returns = port(def.result, &mut vars, limits)?;
    Ok(FunctionSignature::new(
        vars.into_iter().collect(),
        parameters,
        returns,
        limits,
    )?)
}

fn implementation_hash(id: &str, source: &[u8]) -> Sha256 {
    let mut hash = Sha256::new();
    hash.update(b"htlk.function-library/1\n");
    for bytes in [
        id.as_bytes(),
        source,
        include_bytes!("support.rs"),
        htlk_executable::implementation_digest().as_bytes(),
    ] {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    if id == "htlk.mcp-validation" {
        hash.update(include_bytes!("schema.rs"));
    }
    hash
}

pub(super) fn install(
    registry: &mut NativeRegistry,
    limits: &Limits,
    id: &str,
    source: &[u8],
    definitions: &[Definition],
) -> Result<Library, Error> {
    let mut hash = implementation_hash(id, source);
    let (version, mut signatures, mut functions) = if id == "htlk.mcp-content" {
        let mut legacy = NativeRegistry::new(limits)?;
        let original = crate::link_mcp_content_library(&mut legacy, limits)?;
        hash.update(original.implementation_digest().as_bytes());
        (
            "2",
            original.functions().to_vec(),
            legacy.into_functions(original.implementation_digest())?,
        )
    } else {
        ("1", Vec::new(), BTreeMap::new())
    };
    for def in definitions {
        let name: Identifier = def.name.parse().expect("fixed function name");
        signatures.push((name.clone(), signature(def, limits)?));
        functions.insert(name, NativeFunction::new(def.implementation, 1)?);
    }
    let manifest = Library::new(
        id.into(),
        version.into(),
        Digest::from_bytes(hash.finalize().into()),
        signatures,
        limits,
    )?;
    registry.register(manifest.clone(), functions)?;
    Ok(manifest)
}

macro_rules! library {
    ($id:literal, $file:literal, $($name:ident ($($input:ident),*) -> $result:ident = $implementation:expr;)+) => {
        pub(super) fn link(registry: &mut crate::NativeRegistry, limits: &htlk_executable::cbor::Limits)
            -> Result<htlk_executable::Library, crate::NativeRegistryError> {
            install(registry, limits, $id, include_bytes!($file), &[
                $(Definition { name: stringify!($name), inputs: &[$(stringify!($input)),*],
                    result: stringify!($result), implementation: $implementation },)+
            ])
        }
    };
}

pub(super) fn value(args: &[Arg], i: usize) -> Result<&Value, E> {
    match args.get(i) {
        Some(Arg::Value(V::Present(v))) => Ok(v),
        Some(Arg::Value(V::Absent)) => Err(E::AbsentOperand),
        _ => Err(E::OperandType),
    }
}

pub(super) fn integer(args: &[Arg], i: usize) -> Result<i64, E> {
    match value(args, i)? {
        Value::Integer(x) => Ok(*x),
        _ => Err(E::OperandType),
    }
}

pub(super) fn index(args: &[Arg], i: usize) -> Result<usize, E> {
    usize::try_from(integer(args, i)?).map_err(|_| E::InvalidProjection)
}

pub(super) fn array<'a>(
    args: &'a [Arg],
    i: usize,
    meter: &mut Meter<'_>,
) -> Result<&'a [Value], E> {
    match value(args, i)? {
        Value::Array(values) => {
            meter.visit(values.len() as u64)?;
            Ok(values)
        },
        _ => Err(E::OperandType),
    }
}

pub(super) fn optional(item: Option<&Value>, meter: &mut Meter<'_>) -> Output {
    item.map_or(Ok(V::Absent), |v| Ok(V::Present(meter.copy_value(v)?)))
}

pub(super) fn boolean(value: bool) -> Output {
    Ok(V::Present(Value::Bool(value)))
}

pub(super) fn number(n: i64) -> Output {
    Ok(V::Present(Value::Integer(n)))
}

pub(super) fn compare(a: &Value, b: &Value) -> Result<std::cmp::Ordering, E> {
    match (a, b) {
        (Value::Integer(a), Value::Integer(b)) => Ok(a.cmp(b)),
        (Value::Float(a), Value::Float(b)) => Ok(a.get().total_cmp(&b.get())),
        (Value::Text(a), Value::Text(b)) => Ok(a.cmp(b)),
        _ => Err(E::OperandType),
    }
}

#[derive(Default)]
pub(super) struct Items {
    values: Vec<Value>,
    bytes: usize,
}

impl Items {
    pub fn push(&mut self, value: &Value, meter: &mut Meter<'_>) -> Result<(), E> {
        let size = meter.inspect(value)?;
        self.bytes = self
            .bytes
            .checked_add(size)
            .filter(|&n| n < meter.codec_limits().max_document_bytes)
            .ok_or(E::Limit("collection bytes"))?;
        self.values
            .try_reserve(1)
            .map_err(|_| E::AllocationFailed)?;
        self.values.push(value.clone());
        Ok(())
    }

    pub fn finish(self) -> Output {
        Ok(V::Present(Value::Array(self.values)))
    }
}

pub(super) fn collect<'a>(
    values: impl IntoIterator<Item = &'a Value>,
    meter: &mut Meter<'_>,
) -> Output {
    let mut out = Items::default();
    for value in values {
        out.push(value, meter)?;
    }
    out.finish()
}
