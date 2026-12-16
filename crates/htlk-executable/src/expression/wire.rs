use super::*;
use crate::cbor::{Limits, Map, Value};
use crate::record_accounting::RecordAccounting;
use crate::{BuiltinType, Port, TypeContext, ValueTypeKind};
use std::fmt::Write as _;
pub(super) fn allocation(_: std::collections::TryReserveError) -> ExpressionError {
    ExpressionError::AllocationFailed
}
pub(super) fn push<T>(v: &mut Vec<T>, value: T) -> Result<(), ExpressionError> {
    v.try_reserve(1).map_err(allocation)?;
    v.push(value);
    Ok(())
}
pub(super) fn owned(s: &str) -> Result<String, ExpressionError> {
    let mut result = String::new();
    result.try_reserve_exact(s.len()).map_err(allocation)?;
    result.push_str(s);
    Ok(result)
}
pub(super) fn text<'a>(v: &'a Value, site: &'static str) -> Result<&'a str, ExpressionError> {
    if let Value::Text(s) = v {
        Ok(s)
    } else {
        Err(ExpressionError::InvalidShape(site))
    }
}
pub(super) fn array<'a>(v: &'a Value, site: &'static str) -> Result<&'a [Value], ExpressionError> {
    if let Value::Array(v) = v {
        Ok(v)
    } else {
        Err(ExpressionError::InvalidShape(site))
    }
}
pub(super) fn name(v: &Value) -> Result<Identifier, ExpressionError> {
    Ok(text(v, "identifier")?.parse()?)
}
fn digest(v: &Value) -> Result<Digest, ExpressionError> {
    Ok(text(v, "digest")?.parse()?)
}
fn digest_text(value: Digest) -> Result<String, ExpressionError> {
    let mut text = String::new();
    text.try_reserve_exact(71).map_err(allocation)?;
    write!(&mut text, "{value}").expect("String formatting cannot fail");
    Ok(text)
}
fn arity(v: &[Value], n: usize) -> Result<(), ExpressionError> {
    if v.len() == n {
        Ok(())
    } else {
        Err(ExpressionError::InvalidShape("constructor arity"))
    }
}
fn regex_flags(flags: &str, normalize: bool) -> Result<String, ExpressionError> {
    let mut mask = 0;
    for flag in flags.bytes() {
        let bit = match flag {
            b'i' => 1,
            b'm' => 2,
            b's' => 4,
            _ => return Err(ExpressionError::InvalidRegexFlags),
        };
        if mask & bit != 0 {
            return Err(ExpressionError::InvalidRegexFlags);
        }
        mask |= bit;
    }
    let canonical = ["", "i", "m", "im", "s", "is", "ms", "ims"][mask];
    if !normalize && flags != canonical {
        return Err(ExpressionError::NonCanonical("regex flag order"));
    }
    owned(canonical)
}

pub(super) struct Builder<'a> {
    pub(super) accounting: RecordAccounting<'a>,
}
impl<'a> Builder<'a> {
    pub(super) fn new(limits: &'a Limits) -> Result<Self, ExpressionError> {
        Ok(Self {
            accounting: RecordAccounting::new(limits)?,
        })
    }
    pub(super) fn string(&mut self, s: &str, depth: usize) -> Result<String, ExpressionError> {
        self.accounting.text(s, depth)?;
        owned(s)
    }
    pub(super) fn text(&mut self, s: &str, depth: usize) -> Result<Value, ExpressionError> {
        Ok(Value::Text(self.string(s, depth)?))
    }
    pub(super) fn tagged(
        &mut self,
        tag: &str,
        n: usize,
        depth: usize,
    ) -> Result<Vec<Value>, ExpressionError> {
        self.accounting.collection(n, depth)?;
        let mut values = Vec::new();
        push(&mut values, self.text(tag, depth + 1)?)?;
        Ok(values)
    }
    fn scalar(&mut self, s: &ScalarLiteral, depth: usize) -> Result<Value, ExpressionError> {
        let value = match s {
            ScalarLiteral::String(s) => return self.text(s, depth),
            ScalarLiteral::Integer(n) => Value::Integer(*n),
            ScalarLiteral::Float(n) => Value::Float(*n),
            ScalarLiteral::Boolean(b) => Value::Bool(*b),
            ScalarLiteral::Null => Value::Null,
            ScalarLiteral::Bytes(bytes) => return self.bytes(bytes, depth),
        };
        self.accounting.value(&value, depth)?;
        Ok(value)
    }
    fn bytes(&mut self, bytes: &[u8], depth: usize) -> Result<Value, ExpressionError> {
        self.accounting.byte_string(bytes, depth)?;
        let mut copy = Vec::new();
        copy.try_reserve_exact(bytes.len()).map_err(allocation)?;
        copy.extend_from_slice(bytes);
        Ok(Value::Bytes(copy))
    }
    fn path(&mut self, path: &[PathStep], depth: usize) -> Result<Value, ExpressionError> {
        self.accounting.collection(path.len(), depth)?;
        let mut values = Vec::new();
        for step in path {
            let value = match step {
                PathStep::Field(s) => self.text(s, depth + 1)?,
                PathStep::Index(n) => {
                    let n = i64::try_from(*n).map_err(|_| ExpressionError::InvalidIndex)?;
                    self.accounting.integer(n, depth + 1)?;
                    Value::Integer(n)
                }
            };
            push(&mut values, value)?;
        }
        Ok(Value::Array(values))
    }
    fn reference(&mut self, r: &ValueReference, depth: usize) -> Result<Value, ExpressionError> {
        match r {
            ValueReference::Input(n) => self.named("input", &[n.as_str()], depth),
            ValueReference::ScopeOutput(n) => self.named("scope_output", &[n.as_str()], depth),
            ValueReference::Carried(n) => self.named("carried", &[n.as_str()], depth),
            ValueReference::Next(n) => self.named("next", &[n.as_str()], depth),
            ValueReference::Output { node, port } => {
                self.named("output", &[node.as_str(), port.as_str()], depth)
            }
        }
    }
    fn named(&mut self, tag: &str, names: &[&str], depth: usize) -> Result<Value, ExpressionError> {
        let mut values = self.tagged(tag, names.len() + 1, depth)?;
        for name in names {
            push(&mut values, self.text(name, depth + 1)?)?;
        }
        Ok(Value::Array(values))
    }
    fn function(&mut self, id: &FunctionId, depth: usize) -> Result<Value, ExpressionError> {
        match id {
            FunctionId::Core(CoreFunction::Length) => self.named("core", &["length"], depth),
            FunctionId::Core(CoreFunction::Present) => self.named("core", &["present"], depth),
            FunctionId::Library { library, name } => self.library("library", *library, name, depth),
        }
    }
    fn expressions(
        &mut self,
        expressions: &[Expression],
        depth: usize,
    ) -> Result<Value, ExpressionError> {
        self.accounting.collection(expressions.len(), depth)?;
        let mut values = Vec::new();
        for expression in expressions {
            push(&mut values, self.expr(expression.kind(), depth + 1)?)?;
        }
        Ok(Value::Array(values))
    }
    fn expr(&mut self, k: &ExpressionKind, depth: usize) -> Result<Value, ExpressionError> {
        use ExpressionKind as K;
        match k {
            K::Get { value, path } => self.get_expr(value, path, depth),
            K::List(items) => self.list(items, depth),
            K::Record(fields) => self.record(fields, depth),
            K::Call {
                function,
                arguments,
            } => self.call(function, arguments, depth),
            K::Render {
                template,
                arguments,
            } => self.render(*template, arguments, depth),
            K::Not(child) => self.not(child, depth),
            K::Binary {
                operator,
                left,
                right,
            } => self.binary(*operator, left, right, depth),

            other => self.leaf(other, depth),
        }
    }
    fn leaf(&mut self, k: &ExpressionKind, depth: usize) -> Result<Value, ExpressionError> {
        use ExpressionKind as K;
        match k {
            K::Literal(s) => self.literal(s, depth),
            K::Regex { pattern, flags } => self.regex(pattern, flags, depth),
            K::Ref { source, path } => self.ref_expr(source, path, depth),
            K::FunctionRef { library, name } => self.library("function_ref", *library, name, depth),
            K::Status(name) => self.outcome("status", name, depth),
            K::Error(name) => self.outcome("error", name, depth),

            _ => unreachable!("compound expression handled by expr"),
        }
    }
    // Keep large branch-local temporaries out of recursive dispatch frames.
    #[inline(never)]
    fn literal(&mut self, s: &ScalarLiteral, d: usize) -> Result<Value, ExpressionError> {
        let mut v = self.tagged("literal", 2, d)?;
        push(&mut v, self.scalar(s, d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn list(&mut self, items: &[Expression], d: usize) -> Result<Value, ExpressionError> {
        let mut v = self.tagged("list", 2, d)?;
        push(&mut v, self.expressions(items, d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn not(&mut self, child: &Expression, d: usize) -> Result<Value, ExpressionError> {
        let mut v = self.tagged("not", 2, d)?;
        push(&mut v, self.expr(child.kind(), d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn outcome(
        &mut self,
        tag: &str,
        name: &Identifier,
        d: usize,
    ) -> Result<Value, ExpressionError> {
        let mut v = self.tagged(tag, 2, d)?;
        push(&mut v, self.text(name.as_str(), d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn regex(&mut self, pattern: &str, flags: &str, d: usize) -> Result<Value, ExpressionError> {
        let mut v = self.tagged("regex", 3, d)?;
        push(&mut v, self.text(pattern, d + 1)?)?;
        push(&mut v, self.text(flags, d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn ref_expr(
        &mut self,
        source: &ValueReference,
        path: &[PathStep],
        d: usize,
    ) -> Result<Value, ExpressionError> {
        let mut v = self.tagged("ref", 3, d)?;
        push(&mut v, self.reference(source, d + 1)?)?;
        push(&mut v, self.path(path, d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn get_expr(
        &mut self,
        value: &Expression,
        path: &[PathStep],
        d: usize,
    ) -> Result<Value, ExpressionError> {
        if path.is_empty() {
            return Err(ExpressionError::InvalidShape("nonempty get path"));
        }
        let mut v = self.tagged("get", 3, d)?;
        push(&mut v, self.expr(value.kind(), d + 1)?)?;
        push(&mut v, self.path(path, d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn record(
        &mut self,
        fields: &[(String, Expression)],
        d: usize,
    ) -> Result<Value, ExpressionError> {
        let mut v = self.tagged("record", 2, d)?;
        self.accounting.collection(fields.len(), d + 1)?;
        let mut pairs = Vec::new();
        for (name, expression) in fields {
            push(&mut pairs, self.record_pair(name, expression, d + 2)?)?;
        }
        push(&mut v, Value::Array(pairs))?;
        Ok(Value::Array(v))
    }

    fn record_pair(
        &mut self,
        name: &str,
        expression: &Expression,
        d: usize,
    ) -> Result<Value, ExpressionError> {
        self.accounting.collection(2, d)?;
        let mut pair = Vec::new();
        push(&mut pair, self.text(name, d + 1)?)?;
        push(&mut pair, self.expr(expression.kind(), d + 1)?)?;
        Ok(Value::Array(pair))
    }
    #[inline(never)]
    fn call(
        &mut self,
        function: &FunctionId,
        args: &[Expression],
        d: usize,
    ) -> Result<Value, ExpressionError> {
        if matches!(function, FunctionId::Core(_)) && args.len() != 1 {
            return Err(ExpressionError::InvalidShape("core function arity"));
        }
        let mut v = self.tagged("call", 3, d)?;
        push(&mut v, self.function(function, d + 1)?)?;
        push(&mut v, self.expressions(args, d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn library(
        &mut self,
        tag: &str,
        library: Digest,
        name: &Identifier,
        d: usize,
    ) -> Result<Value, ExpressionError> {
        let mut v = self.tagged(tag, 3, d)?;
        push(&mut v, self.text(&digest_text(library)?, d + 1)?)?;
        push(&mut v, self.text(name.as_str(), d + 1)?)?;
        Ok(Value::Array(v))
    }
    #[inline(never)]
    fn render(
        &mut self,
        template: Digest,
        args: &[(Identifier, Expression)],
        d: usize,
    ) -> Result<Value, ExpressionError> {
        let mut v = self.tagged("render", 3, d)?;
        push(&mut v, self.text(&digest_text(template)?, d + 1)?)?;

        push(&mut v, self.render_arguments(args, d + 1)?)?;
        Ok(Value::Array(v))
    }
    fn render_arguments(
        &mut self,
        args: &[(Identifier, Expression)],
        depth: usize,
    ) -> Result<Value, ExpressionError> {
        self.accounting.collection(args.len(), depth)?;
        let mut pairs = Vec::new();
        for (name, expr) in args {
            let key = self.string(name.as_str(), depth + 1)?;
            let value = self.expr(expr.kind(), depth + 1)?;
            push(&mut pairs, (key, value))?;
        }

        Ok(Value::Map(Map::try_from_entries(pairs)?))
    }
    #[inline(never)]
    fn binary(
        &mut self,
        op: BinaryOperator,
        left: &Expression,
        right: &Expression,
        d: usize,
    ) -> Result<Value, ExpressionError> {
        let mut v = self.tagged(op.as_str(), 3, d)?;
        push(&mut v, self.expr(left.kind(), d + 1)?)?;
        push(&mut v, self.expr(right.kind(), d + 1)?)?;
        Ok(Value::Array(v))
    }
    pub(super) fn parameter(&mut self, port: &Port, d: usize) -> Result<Value, ExpressionError> {
        let p = match port.value_type().kind() {
            ValueTypeKind::Builtin(
                p @ (BuiltinType::String
                | BuiltinType::Integer
                | BuiltinType::Float
                | BuiltinType::Boolean),
            ) => p,
            _ => return Err(ExpressionError::InvalidTemplateParameter),
        };
        self.accounting.collection(2, d)?;
        let ty = self.string("type", d + 1)?;
        let value = self.text(p.as_str(), d + 1)?;
        let required = self.string("required", d + 1)?;
        self.accounting.boolean(d + 1)?;
        Ok(Value::Map(Map::try_from_entries([
            (ty, value),
            (required, Value::Bool(port.required())),
        ])?))
    }
}

pub(super) fn expression_value(
    kind: &ExpressionKind,
    limits: &Limits,
) -> Result<Value, ExpressionError> {
    Builder::new(limits)?.expr(kind, 0)
}

fn parse_scalar(v: &Value) -> Result<ScalarLiteral, ExpressionError> {
    Ok(match v {
        Value::Text(s) => ScalarLiteral::String(owned(s)?),
        Value::Integer(n) => ScalarLiteral::Integer(*n),
        Value::Float(n) => ScalarLiteral::Float(*n),
        Value::Bool(b) => ScalarLiteral::Boolean(*b),
        Value::Null => ScalarLiteral::Null,
        Value::Bytes(v) => {
            let mut copy = Vec::new();
            copy.try_reserve_exact(v.len()).map_err(allocation)?;
            copy.extend_from_slice(v);
            ScalarLiteral::Bytes(copy)
        }
        _ => return Err(ExpressionError::InvalidShape("scalar literal")),
    })
}
fn parse_path(v: &Value) -> Result<Vec<PathStep>, ExpressionError> {
    let mut path = Vec::new();
    for v in array(v, "path")? {
        push(
            &mut path,
            match v {
                Value::Text(s) => PathStep::Field(owned(s)?),
                Value::Integer(n) => {
                    PathStep::Index(u64::try_from(*n).map_err(|_| ExpressionError::InvalidIndex)?)
                }
                _ => return Err(ExpressionError::InvalidShape("path step")),
            },
        )?;
    }
    Ok(path)
}
fn parse_reference(v: &Value) -> Result<ValueReference, ExpressionError> {
    let v = array(v, "value reference")?;
    let tag = text(
        v.first()
            .ok_or(ExpressionError::InvalidShape("value reference"))?,
        "reference tag",
    )?;
    arity(v, if tag == "output" { 3 } else { 2 })?;

    parse_reference_fields(tag, v)
}
fn parse_reference_fields(tag: &str, v: &[Value]) -> Result<ValueReference, ExpressionError> {
    match tag {
        "input" => name(&v[1]).map(ValueReference::Input),
        "scope_output" => name(&v[1]).map(ValueReference::ScopeOutput),
        "carried" => name(&v[1]).map(ValueReference::Carried),
        "next" => name(&v[1]).map(ValueReference::Next),
        "output" => Ok(ValueReference::Output {
            node: name(&v[1])?,
            port: name(&v[2])?,
        }),
        _ => Err(ExpressionError::InvalidShape("reference tag")),
    }
}
fn parse_function(v: &Value) -> Result<FunctionId, ExpressionError> {
    let v = array(v, "function id")?;
    let tag = text(
        v.first().ok_or(ExpressionError::UnknownFunction)?,
        "function tag",
    )?;
    match tag {
        "core" => core_function(v),
        "library" => library_function(v),
        _ => Err(ExpressionError::UnknownFunction),
    }
}

fn core_function(v: &[Value]) -> Result<FunctionId, ExpressionError> {
    arity(v, 2)?;
    Ok(FunctionId::Core(match text(&v[1], "core function")? {
        "length" => CoreFunction::Length,
        "present" => CoreFunction::Present,
        _ => return Err(ExpressionError::UnknownFunction),
    }))
}

fn library_function(v: &[Value]) -> Result<FunctionId, ExpressionError> {
    arity(v, 3)?;
    Ok(FunctionId::Library {
        library: digest(&v[1])?,
        name: name(&v[2])?,
    })
}
pub(super) fn parse_expression(
    value: &Value,
    limits: &Limits,
    normalize: bool,
) -> Result<Expression, ExpressionError> {
    let (tag, v) = expression_parts(value)?;
    match tag {
        "literal" | "regex" | "ref" | "function_ref" | "status" | "error" => {
            parse_leaf(tag, v, normalize)
        }
        "get" => parse_get(v, limits, normalize),
        "list" => parse_list(&v[1], limits, normalize),
        "record" => parse_record(&v[1], limits, normalize),
        "call" => parse_call(v, limits, normalize),
        "render" => parse_render(v, limits, normalize),
        "not" => parse_not(&v[1], limits, normalize),
        _ => parse_binary(
            BinaryOperator::parse(tag).expect("operator checked above"),
            v,
            limits,
            normalize,
        ),
    }
}

fn expression_parts(value: &Value) -> Result<(&str, &[Value]), ExpressionError> {
    let v = array(value, "expression")?;
    let tag = text(
        v.first()
            .ok_or(ExpressionError::InvalidShape("expression tag"))?,
        "expression tag",
    )?;
    let n = match tag {
        "literal" | "list" | "record" | "status" | "error" | "not" => 2,
        "regex" | "ref" | "get" | "call" | "function_ref" | "render" => 3,
        _ if BinaryOperator::parse(tag).is_some() => 3,
        _ => return Err(ExpressionError::UnknownConstructor),
    };
    arity(v, n)?;
    Ok((tag, v))
}
fn wrap(kind: ExpressionKind) -> Expression {
    Expression {
        kind: Box::new(kind),
    }
}

#[inline(never)]
fn parse_not(v: &Value, l: &Limits, n: bool) -> Result<Expression, ExpressionError> {
    Ok(wrap(ExpressionKind::Not(Box::new(parse_expression(
        v, l, n,
    )?))))
}

#[inline(never)]
fn parse_list(v: &Value, l: &Limits, n: bool) -> Result<Expression, ExpressionError> {
    Ok(wrap(ExpressionKind::List(parse_expressions(v, l, n)?)))
}

// Leaf parsing has no expression recursion. Keep its larger temporary values
// out of every recursive dispatch frame.
#[inline(never)]
fn parse_leaf(tag: &str, v: &[Value], normalize: bool) -> Result<Expression, ExpressionError> {
    use ExpressionKind as K;

    let kind = match tag {
        "literal" => parse_scalar(&v[1]).map(K::Literal),
        "regex" => parse_regex(v, normalize),
        "ref" => parse_ref(v),
        "function_ref" => parse_function_ref(v),
        "status" => name(&v[1]).map(K::Status),
        "error" => name(&v[1]).map(K::Error),
        _ => Err(ExpressionError::UnknownConstructor),
    };
    kind.map(wrap)
}
fn parse_regex(v: &[Value], normalize: bool) -> Result<ExpressionKind, ExpressionError> {
    Ok(ExpressionKind::Regex {
        pattern: owned(text(&v[1], "regex pattern")?)?,
        flags: regex_flags(text(&v[2], "regex flags")?, normalize)?,
    })
}
fn parse_ref(v: &[Value]) -> Result<ExpressionKind, ExpressionError> {
    Ok(ExpressionKind::Ref {
        source: parse_reference(&v[1])?,
        path: parse_path(&v[2])?,
    })
}
fn parse_function_ref(v: &[Value]) -> Result<ExpressionKind, ExpressionError> {
    Ok(ExpressionKind::FunctionRef {
        library: digest(&v[1])?,
        name: name(&v[2])?,
    })
}
#[inline(never)]
fn parse_expressions(v: &Value, l: &Limits, n: bool) -> Result<Vec<Expression>, ExpressionError> {
    let mut result = Vec::new();
    for v in array(v, "expression list")? {
        push(&mut result, parse_expression(v, l, n)?)?;
    }
    Ok(result)
}
#[inline(never)]
fn parse_get(v: &[Value], l: &Limits, n: bool) -> Result<Expression, ExpressionError> {
    let mut base = parse_expression(&v[1], l, n)?;

    let path = parse_path(&v[2])?;
    if path.is_empty() {
        return Err(ExpressionError::InvalidShape("nonempty get path"));
    }
    let (before, reason) = match base.kind.as_mut() {
        ExpressionKind::Ref { path, .. } => (path, "get on reference"),
        ExpressionKind::Get { path, .. } => (path, "nested get"),
        _ => {
            return Ok(wrap(ExpressionKind::Get {
                value: Box::new(base),
                path,
            }));
        }
    };
    if !n {
        return Err(ExpressionError::NonCanonical(reason));
    }
    before.try_reserve(path.len()).map_err(allocation)?;
    before.extend(path);
    Ok(base)
}
#[inline(never)]
fn parse_record(v: &Value, l: &Limits, n: bool) -> Result<Expression, ExpressionError> {
    let mut fields = Vec::new();
    for v in array(v, "record expression fields")? {
        let pair = array(v, "record expression pair")?;
        arity(pair, 2)?;
        push(
            &mut fields,
            (
                owned(text(&pair[0], "record key")?)?,
                parse_expression(&pair[1], l, n)?,
            ),
        )?;
    }

    check_fields(&mut fields, n)?;
    Ok(wrap(ExpressionKind::Record(fields)))
}
fn check_fields(fields: &mut [(String, Expression)], n: bool) -> Result<(), ExpressionError> {
    if n {
        fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
    for pair in fields.windows(2) {
        if pair[0].0 == pair[1].0 {
            return Err(ExpressionError::DuplicateField);
        }
        if pair[0].0 > pair[1].0 {
            return Err(ExpressionError::NonCanonical("record field UTF-8 order"));
        }
    }
    Ok(())
}
#[inline(never)]
fn parse_call(v: &[Value], l: &Limits, n: bool) -> Result<Expression, ExpressionError> {
    let function = parse_function(&v[1])?;
    if matches!(function, FunctionId::Core(_)) && array(&v[2], "call arguments")?.len() != 1 {
        return Err(ExpressionError::InvalidShape("core function arity"));
    }
    Ok(wrap(ExpressionKind::Call {
        function,
        arguments: parse_expressions(&v[2], l, n)?,
    }))
}
#[inline(never)]
fn parse_render(v: &[Value], l: &Limits, n: bool) -> Result<Expression, ExpressionError> {
    let template = digest(&v[1])?;
    let Value::Map(map) = &v[2] else {
        return Err(ExpressionError::InvalidShape("render arguments"));
    };
    let mut arguments = Vec::new();
    for (key, value) in map.iter() {
        push(
            &mut arguments,
            (key.parse::<Identifier>()?, parse_expression(value, l, n)?),
        )?;
    }
    // Wire map order is the codec's order; evaluation order is decoded UTF-8.
    arguments.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(wrap(ExpressionKind::Render {
        template,
        arguments,
    }))
}
#[inline(never)]
fn parse_binary(
    op: BinaryOperator,
    v: &[Value],
    l: &Limits,
    n: bool,
) -> Result<Expression, ExpressionError> {
    Ok(wrap(ExpressionKind::Binary {
        operator: op,
        left: Box::new(parse_expression(&v[1], l, n)?),
        right: Box::new(parse_expression(&v[2], l, n)?),
    }))
}

pub(super) fn parse_parameter(v: &Value, limits: &Limits) -> Result<Port, ExpressionError> {
    let port = Port::from_value(v, TypeContext::Value, limits)?;
    if !matches!(
        port.value_type().kind(),
        ValueTypeKind::Builtin(
            BuiltinType::String | BuiltinType::Integer | BuiltinType::Float | BuiltinType::Boolean
        )
    ) {
        return Err(ExpressionError::InvalidTemplateParameter);
    }
    Ok(port)
}
