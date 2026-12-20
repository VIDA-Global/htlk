use super::*;
use std::fmt::Write as _;

use crate::cbor as htlk_cbor;
use htlk_cbor::{Limits, Map, Value};

use crate::record_accounting::RecordAccounting;
use crate::{BuiltinType, TypeContext, ValueTypeKind};

fn allocation(_: std::collections::TryReserveError) -> GraphRecordError {
    GraphRecordError::AllocationFailed
}

fn owned(s: &str) -> Result<String, GraphRecordError> {
    let mut v = String::new();
    v.try_reserve_exact(s.len()).map_err(allocation)?;
    v.push_str(s);
    Ok(v)
}

fn push<T>(v: &mut Vec<T>, item: T) -> Result<(), GraphRecordError> {
    v.try_reserve(1).map_err(allocation)?;
    v.push(item);
    Ok(())
}

fn digest_text(d: Digest) -> Result<String, GraphRecordError> {
    let mut s = String::new();
    s.try_reserve_exact(71).map_err(allocation)?;
    write!(&mut s, "{d}").expect("String formatting cannot fail");
    Ok(s)
}

fn array<'a>(v: &'a Value, site: &'static str) -> Result<&'a [Value], GraphRecordError> {
    match v {
        Value::Array(v) => Ok(v),
        _ => Err(GraphRecordError::InvalidShape(site)),
    }
}

fn text<'a>(v: &'a Value, site: &'static str) -> Result<&'a str, GraphRecordError> {
    match v {
        Value::Text(v) => Ok(v),
        _ => Err(GraphRecordError::InvalidShape(site)),
    }
}

fn id(v: &Value) -> Result<Identifier, GraphRecordError> {
    Ok(text(v, "identifier")?.parse()?)
}

fn digest(v: &Value) -> Result<Digest, GraphRecordError> {
    Ok(text(v, "digest")?.parse()?)
}

fn arity(v: &[Value], n: usize) -> Result<(), GraphRecordError> {
    if v.len() == n {
        Ok(())
    } else {
        Err(GraphRecordError::InvalidShape("constructor arity"))
    }
}

fn bound(n: u64, field: &'static str) -> Result<i64, GraphRecordError> {
    if n == 0 || n > i64::MAX as u64 {
        Err(GraphRecordError::InvalidBound(field))
    } else {
        Ok(n as i64)
    }
}

fn read_bound(v: &Value, field: &'static str) -> Result<u64, GraphRecordError> {
    match v {
        Value::Integer(n) if *n > 0 => Ok(*n as u64),
        _ => Err(GraphRecordError::InvalidBound(field)),
    }
}

fn closed<'a>(
    v: &'a Value,
    name: &'static str,
    fields: &[&'static str],
) -> Result<&'a Map, GraphRecordError> {
    let Value::Map(map) = v else {
        return Err(GraphRecordError::InvalidShape(name));
    };
    if map.iter().any(|(key, _)| !fields.contains(&key)) {
        return Err(GraphRecordError::UnknownField(name));
    }
    for field in fields {
        if map.get(field).is_none() {
            return Err(GraphRecordError::MissingField(field));
        }
    }
    Ok(map)
}

fn field<'a>(m: &'a Map, key: &str) -> &'a Value {
    m.get(key).expect("required fields checked")
}

struct Builder<'a> {
    limits: &'a Limits,
    accounting: RecordAccounting<'a>,
}

impl<'a> Builder<'a> {
    fn new(l: &'a Limits) -> Result<Self, GraphRecordError> {
        Ok(Self {
            limits: l,
            accounting: RecordAccounting::new(l)?,
        })
    }

    fn string(&mut self, s: &str, d: usize) -> Result<String, GraphRecordError> {
        self.accounting.text(s, d)?;
        owned(s)
    }

    fn text(&mut self, s: &str, d: usize) -> Result<Value, GraphRecordError> {
        Ok(Value::Text(self.string(s, d)?))
    }

    fn tag(&mut self, s: &str, n: usize, d: usize) -> Result<Vec<Value>, GraphRecordError> {
        self.accounting.collection(n, d)?;
        let mut v = Vec::new();
        push(&mut v, self.text(s, d + 1)?)?;
        Ok(v)
    }

    fn child(&mut self, value: Value, depth: usize) -> Result<Value, GraphRecordError> {
        self.accounting.value(&value, depth)?;
        Ok(value)
    }

    fn expression(&mut self, e: &Expression, depth: usize) -> Result<Value, GraphRecordError> {
        self.child(e.to_value(self.limits)?, depth)
    }

    fn ports(
        &mut self,
        entries: &[(Identifier, Port)],
        d: usize,
    ) -> Result<Value, GraphRecordError> {
        self.accounting.collection(entries.len(), d)?;
        let mut fields = Vec::new();
        for (name, port) in entries {
            let key = self.string(name.as_str(), d + 1)?;
            let value = self.child(port.to_value(TypeContext::Value, self.limits)?, d + 1)?;
            push(&mut fields, (key, value))?;
        }
        Ok(Value::Map(Map::try_from_entries(fields)?))
    }

    fn endpoint(
        &mut self,
        tag: &str,
        names: &[&Identifier],
        d: usize,
    ) -> Result<Value, GraphRecordError> {
        self.accounting.collection(names.len() + 1, d)?;
        let mut values = Vec::new();
        for part in std::iter::once(tag).chain(names.iter().map(|name| name.as_str())) {
            push(&mut values, self.text(part, d + 1)?)?;
        }
        Ok(Value::Array(values))
    }

    fn source(&mut self, source: &EdgeSource, d: usize) -> Result<Value, GraphRecordError> {
        match source {
            EdgeSource::Input(n) => self.endpoint("input", &[n], d),
            EdgeSource::Carried(n) => self.endpoint("carried", &[n], d),
            EdgeSource::Output { node, port } => self.endpoint("output", &[node, port], d),
        }
    }

    fn destination(
        &mut self,
        destination: &EdgeDestination,
        d: usize,
    ) -> Result<Value, GraphRecordError> {
        match destination {
            EdgeDestination::Output(n) => self.endpoint("output", &[n], d),
            EdgeDestination::Next(n) => self.endpoint("next", &[n], d),
            EdgeDestination::Input { node, port } => self.endpoint("input", &[node, port], d),
        }
    }

    fn field(
        &mut self,
        key: &str,
        depth: usize,
        build: impl FnOnce(&mut Self, usize) -> Result<Value, GraphRecordError>,
    ) -> Result<(String, Value), GraphRecordError> {
        Ok((self.string(key, depth)?, build(self, depth)?))
    }

    fn edge(&mut self, edge: &Edge, d: usize) -> Result<Value, GraphRecordError> {
        self.accounting.collection(4, d)?;

        Ok(Value::Map(Map::try_from_entries([
            self.field("id", d + 1, |b, d| b.text(edge.id.as_str(), d))?,
            self.field("source", d + 1, |b, d| b.source(&edge.source, d))?,
            self.field("destination", d + 1, |b, d| {
                b.destination(&edge.destination, d)
            })?,
            self.field("guard", d + 1, |b, d| b.expression(&edge.guard, d))?,
        ])?))
    }

    fn operation(&mut self, op: &Operation, d: usize) -> Result<Value, GraphRecordError> {
        match op {
            Operation::Eval(expr) => self.eval(expr, d),
            Operation::Inspect(query) => {
                let mut v = self.tag("inspect", 2, d)?;
                push(&mut v, self.text(query.name(), d + 1)?)?;
                Ok(Value::Array(v))
            },
            Operation::Mcp { binding, retry } => self.mcp(*binding, retry, d),
            Operation::Scope(scope) => self.scope_reference(*scope, d),
            Operation::Loop {
                body,
                initializers,
                until,
                max_iterations,
            } => self.loop_op(*body, initializers, until, *max_iterations, d),

            Operation::Wait { topic, timeout_ms } => self.wait(topic, *timeout_ms, d),
        }
    }

    fn eval(&mut self, expr: &Expression, d: usize) -> Result<Value, GraphRecordError> {
        let mut v = self.tag("eval", 2, d)?;
        push(&mut v, self.expression(expr, d + 1)?)?;
        Ok(Value::Array(v))
    }

    fn mcp(
        &mut self,
        binding: Digest,
        retry: &RetryPolicy,
        d: usize,
    ) -> Result<Value, GraphRecordError> {
        let mut v = self.tag("mcp", 3, d)?;
        push(&mut v, self.text(&digest_text(binding)?, d + 1)?)?;
        push(&mut v, self.child(retry.to_value(self.limits)?, d + 1)?)?;
        Ok(Value::Array(v))
    }

    fn scope_reference(&mut self, scope: Digest, d: usize) -> Result<Value, GraphRecordError> {
        let mut v = self.tag("scope", 2, d)?;
        push(&mut v, self.text(&digest_text(scope)?, d + 1)?)?;
        Ok(Value::Array(v))
    }

    fn wait(&mut self, topic: &str, timeout_ms: u64, d: usize) -> Result<Value, GraphRecordError> {
        let n = bound(timeout_ms, "timeout_ms")?;
        let mut v = self.tag("wait", 3, d)?;
        push(&mut v, self.text(topic, d + 1)?)?;
        self.accounting.integer(n, d + 1)?;
        push(&mut v, Value::Integer(n))?;
        Ok(Value::Array(v))
    }

    fn initializers(
        &mut self,
        initializers: &[(Identifier, Identifier)],
        d: usize,
    ) -> Result<Value, GraphRecordError> {
        self.accounting.collection(initializers.len(), d)?;
        let mut entries = Vec::new();
        for (carried, input) in initializers {
            let key = self.string(carried.as_str(), d + 1)?;
            push(&mut entries, (key, self.text(input.as_str(), d + 1)?))?;
        }

        Ok(Value::Map(Map::try_from_entries(entries)?))
    }

    fn loop_header(
        &mut self,
        body: Digest,
        initializers: &[(Identifier, Identifier)],
        d: usize,
    ) -> Result<Vec<Value>, GraphRecordError> {
        let mut v = self.tag("loop", 5, d)?;
        push(&mut v, self.text(&digest_text(body)?, d + 1)?)?;

        push(&mut v, self.initializers(initializers, d + 1)?)?;
        Ok(v)
    }

    fn loop_op(
        &mut self,
        body: Digest,
        initializers: &[(Identifier, Identifier)],
        until: &Expression,
        max: u64,
        d: usize,
    ) -> Result<Value, GraphRecordError> {
        let n = bound(max, "max_iterations")?;

        let mut v = self.loop_header(body, initializers, d)?;
        push(&mut v, self.expression(until, d + 1)?)?;
        self.accounting.integer(n, d + 1)?;
        push(&mut v, Value::Integer(n))?;
        Ok(Value::Array(v))
    }

    fn port_field(
        &mut self,
        key: &str,
        table: &PortTable,
        d: usize,
    ) -> Result<(String, Value), GraphRecordError> {
        self.field(key, d, |b, d| b.ports(&table.entries, d))
    }

    fn contracts(
        &mut self,
        pre: &Expression,
        post: &Expression,
        d: usize,
    ) -> Result<[(String, Value); 2], GraphRecordError> {
        Ok([
            self.field("preconditions", d, |b, d| b.expression(pre, d))?,
            self.field("postconditions", d, |b, d| b.expression(post, d))?,
        ])
    }

    fn limits_field(
        &mut self,
        limits: &ExecutionLimits,
        d: usize,
    ) -> Result<(String, Value), GraphRecordError> {
        self.field("limits", d, |b, d| b.child(limits.to_value(b.limits)?, d))
    }

    fn node_interface(
        &mut self,
        f: &NodeFields,
        d: usize,
    ) -> Result<[(String, Value); 3], GraphRecordError> {
        Ok([
            self.field("id", d, |b, d| b.text(f.id.as_str(), d))?,
            self.port_field("inputs", &f.inputs, d)?,
            self.port_field("outputs", &f.outputs, d)?,
        ])
    }

    fn node(&mut self, f: &NodeFields, d: usize) -> Result<Value, GraphRecordError> {
        validate_node(f, self.limits)?;
        self.accounting.collection(8, d)?;

        let d = d + 1;
        let [id, inputs, outputs] = self.node_interface(f, d)?;
        let guard = self.field("guard", d, |b, d| b.expression(&f.guard, d))?;
        let [pre, post] = self.contracts(&f.preconditions, &f.postconditions, d)?;
        let limits = self.limits_field(&f.limits, d)?;
        let operation = self.field("operation", d, |b, d| b.operation(&f.operation, d))?;
        Ok(Value::Map(Map::try_from_entries([
            id, inputs, outputs, guard, pre, post, limits, operation,
        ])?))
    }

    fn declarations<T>(
        &mut self,
        values: &[T],
        depth: usize,
        build: impl Fn(&mut Self, &T, usize) -> Result<Value, GraphRecordError>,
    ) -> Result<Value, GraphRecordError> {
        self.accounting.collection(values.len(), depth)?;
        let mut entries = Vec::new();
        for item in values {
            push(&mut entries, build(self, item, depth + 1)?)?;
        }
        Ok(Value::Array(entries))
    }

    fn scope(&mut self, f: &ScopeFields) -> Result<Value, GraphRecordError> {
        self.accounting.collection(8, 0)?;

        let inputs = self.port_field("inputs", &f.inputs, 1)?;
        let outputs = self.port_field("outputs", &f.outputs, 1)?;
        let carried = self.port_field("carried", &f.carried, 1)?;
        let nodes = self.field("nodes", 1, |b, d| {
            b.declarations(&f.nodes, d, |b, n, d| b.node(&n.fields, d))
        })?;
        let edges = self.field("edges", 1, |b, d| b.declarations(&f.edges, d, Self::edge))?;
        let [pre, post] = self.contracts(&f.preconditions, &f.postconditions, 1)?;
        let limits = self.limits_field(&f.limits, 1)?;
        Ok(Value::Map(Map::try_from_entries([
            inputs, outputs, carried, nodes, edges, pre, post, limits,
        ])?))
    }
}

pub(super) fn ports(entries: &[(Identifier, Port)], l: &Limits) -> Result<Value, GraphRecordError> {
    Builder::new(l)?.ports(entries, 0)
}

pub(super) fn edge(e: &Edge, l: &Limits) -> Result<Value, GraphRecordError> {
    Builder::new(l)?.edge(e, 0)
}

pub(super) fn operation(o: &Operation, l: &Limits) -> Result<Value, GraphRecordError> {
    Builder::new(l)?.operation(o, 0)
}

pub(super) fn node(n: &NodeFields, l: &Limits) -> Result<Value, GraphRecordError> {
    Builder::new(l)?.node(n, 0)
}

pub(super) fn scope(s: &ScopeFields, l: &Limits) -> Result<Value, GraphRecordError> {
    Builder::new(l)?.scope(s)
}

pub(super) fn parse_ports(v: &Value, l: &Limits) -> Result<PortTable, GraphRecordError> {
    let Value::Map(map) = v else {
        return Err(GraphRecordError::InvalidShape("port table"));
    };
    let mut entries = Vec::new();
    for (key, value) in map.iter() {
        push(
            &mut entries,
            (
                key.parse::<Identifier>()?,
                Port::from_value(value, TypeContext::Value, l)?,
            ),
        )?;
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(PortTable { entries })
}

fn endpoint<'a>(
    value: &'a Value,
    site: &'static str,
    tag_site: &'static str,
    paired: &str,
) -> Result<(&'a str, &'a [Value]), GraphRecordError> {
    let v = array(value, site)?;
    let tag = text(
        v.first().ok_or(GraphRecordError::InvalidShape(site))?,
        tag_site,
    )?;
    arity(
        v,
        if tag == paired {
            3
        } else {
            2
        },
    )?;
    Ok((tag, v))
}

fn parse_source(v: &Value) -> Result<EdgeSource, GraphRecordError> {
    let (tag, v) = endpoint(v, "source", "source tag", "output")?;
    match tag {
        "input" => Ok(EdgeSource::Input(id(&v[1])?)),
        "output" => Ok(EdgeSource::Output {
            node: id(&v[1])?,
            port: id(&v[2])?,
        }),
        "carried" => Ok(EdgeSource::Carried(id(&v[1])?)),
        _ => Err(GraphRecordError::InvalidShape("source tag")),
    }
}

fn parse_destination(v: &Value) -> Result<EdgeDestination, GraphRecordError> {
    let (tag, v) = endpoint(v, "destination", "destination tag", "input")?;
    match tag {
        "output" => Ok(EdgeDestination::Output(id(&v[1])?)),
        "input" => Ok(EdgeDestination::Input {
            node: id(&v[1])?,
            port: id(&v[2])?,
        }),
        "next" => Ok(EdgeDestination::Next(id(&v[1])?)),
        _ => Err(GraphRecordError::InvalidShape("destination tag")),
    }
}

pub(super) fn parse_edge(v: &Value, l: &Limits) -> Result<Edge, GraphRecordError> {
    let m = closed(v, "edge", &["destination", "guard", "id", "source"])?;
    Ok(Edge {
        id: id(field(m, "id"))?,
        source: parse_source(field(m, "source"))?,
        destination: parse_destination(field(m, "destination"))?,
        guard: Expression::from_value(field(m, "guard"), l)?,
    })
}

pub(super) fn parse_operation(v: &Value, l: &Limits) -> Result<Operation, GraphRecordError> {
    let v = array(v, "operation")?;
    match operation_tag(v)? {
        "eval" => Expression::from_value(&v[1], l)
            .map(Operation::Eval)
            .map_err(Into::into),
        "scope" => digest(&v[1]).map(Operation::Scope),
        "mcp" => parse_mcp(v, l),
        "wait" => parse_wait(v),
        "inspect" => parse_inspection(&v[1]),
        "loop" => parse_loop(v, l),
        _ => Err(GraphRecordError::UnknownOperation),
    }
}

fn parse_inspection(name: &Value) -> Result<Operation, GraphRecordError> {
    InspectionQuery::parse(text(name, "inspection name")?)
        .map(Operation::Inspect)
        .ok_or(GraphRecordError::UnknownOperation)
}

fn operation_tag(v: &[Value]) -> Result<&str, GraphRecordError> {
    let tag = text(
        v.first().ok_or(GraphRecordError::UnknownOperation)?,
        "operation tag",
    )?;
    let n = match tag {
        "eval" | "scope" | "inspect" => 2,
        "mcp" | "wait" => 3,
        "loop" => 5,
        _ => return Err(GraphRecordError::UnknownOperation),
    };
    arity(v, n)?;
    Ok(tag)
}

fn parse_mcp(v: &[Value], l: &Limits) -> Result<Operation, GraphRecordError> {
    Ok(Operation::Mcp {
        binding: digest(&v[1])?,
        retry: RetryPolicy::from_value(&v[2], l)?,
    })
}

fn parse_wait(v: &[Value]) -> Result<Operation, GraphRecordError> {
    Ok(Operation::Wait {
        topic: owned(text(&v[1], "wait topic")?)?,
        timeout_ms: read_bound(&v[2], "timeout_ms")?,
    })
}

fn parse_loop(v: &[Value], l: &Limits) -> Result<Operation, GraphRecordError> {
    let body = digest(&v[1])?;
    let Value::Map(map) = &v[2] else {
        return Err(GraphRecordError::InvalidShape("loop initializers"));
    };
    let mut initializers = Vec::new();
    for (key, value) in map.iter() {
        push(&mut initializers, (key.parse::<Identifier>()?, id(value)?))?;
    }
    initializers.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(Operation::Loop {
        body,
        initializers,
        until: Expression::from_value(&v[3], l)?,
        max_iterations: read_bound(&v[4], "max_iterations")?,
    })
}

fn node_fields(m: &Map, l: &Limits) -> Result<NodeFields, GraphRecordError> {
    let operation = parse_operation(field(m, "operation"), l)?;
    let fields = NodeFields {
        id: id(field(m, "id"))?,
        inputs: parse_ports(field(m, "inputs"), l)?,
        outputs: parse_ports(field(m, "outputs"), l)?,
        guard: Expression::from_value(field(m, "guard"), l)?,
        preconditions: Expression::from_value(field(m, "preconditions"), l)?,
        postconditions: Expression::from_value(field(m, "postconditions"), l)?,
        limits: ExecutionLimits::from_value(field(m, "limits"), l)?,
        operation,
    };
    Ok(fields)
}

pub(super) fn parse_node(v: &Value, l: &Limits) -> Result<Node, GraphRecordError> {
    let m = closed(
        v,
        "node",
        &[
            "guard",
            "id",
            "inputs",
            "limits",
            "operation",
            "outputs",
            "postconditions",
            "preconditions",
        ],
    )?;
    let fields = node_fields(m, l)?;
    validate_node(&fields, l)?;
    Ok(Node { fields: Box::new(fields) })
}

fn parse_declarations<T>(
    m: &Map,
    key: &'static str,
    l: &Limits,
    parse: fn(&Value, &Limits) -> Result<T, GraphRecordError>,
) -> Result<Vec<T>, GraphRecordError> {
    let mut values = Vec::new();
    for v in array(field(m, key), key)? {
        push(&mut values, parse(v, l)?)?;
    }
    Ok(values)
}

fn scope_fields(
    m: &Map,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    l: &Limits,
) -> Result<ScopeFields, GraphRecordError> {
    let fields = ScopeFields {
        inputs: parse_ports(field(m, "inputs"), l)?,
        outputs: parse_ports(field(m, "outputs"), l)?,
        carried: parse_ports(field(m, "carried"), l)?,
        nodes,
        edges,
        preconditions: Expression::from_value(field(m, "preconditions"), l)?,
        postconditions: Expression::from_value(field(m, "postconditions"), l)?,
        limits: ExecutionLimits::from_value(field(m, "limits"), l)?,
    };
    Ok(fields)
}

pub(super) fn parse_scope(
    v: &Value,
    l: &Limits,
    normalize: bool,
) -> Result<Scope, GraphRecordError> {
    let m = closed(
        v,
        "scope",
        &[
            "carried",
            "edges",
            "inputs",
            "limits",
            "nodes",
            "outputs",
            "postconditions",
            "preconditions",
        ],
    )?;

    let mut nodes = parse_declarations(m, "nodes", l, parse_node)?;
    let mut edges = parse_declarations(m, "edges", l, parse_edge)?;
    if normalize {
        nodes.sort_unstable_by(|a, b| a.id().cmp(b.id()));
        edges.sort_unstable_by(|a, b| a.id().cmp(b.id()));
    }
    ordered(nodes.iter().map(Node::id), "node")?;
    ordered(edges.iter().map(Edge::id), "edge")?;
    let fields = scope_fields(m, nodes, edges, l)?;
    Ok(Scope { fields: Box::new(fields) })
}

fn ordered<'a>(
    ids: impl Iterator<Item = &'a Identifier>,
    kind: &'static str,
) -> Result<(), GraphRecordError> {
    let mut previous = None;
    for id in ids {
        if previous == Some(id) {
            return Err(GraphRecordError::DuplicateId(kind));
        }
        if previous.is_some_and(|old| old > id) {
            return Err(GraphRecordError::NonCanonicalOrder(kind));
        }
        previous = Some(id);
    }
    Ok(())
}

fn validate_node(f: &NodeFields, limits: &Limits) -> Result<(), GraphRecordError> {
    if let Operation::Inspect(query) = f.operation {
        let (inputs, outputs) = query.expected_ports(&f.outputs, limits)?;
        if inputs != f.inputs || outputs != f.outputs {
            return Err(GraphRecordError::InvalidPorts("inspection interface"));
        }
    }
    if [
        "inputs",
        "outputs",
        "carried",
        "next",
        "length",
        "present",
        "status",
        "error",
        "render",
        "mcp",
        "predicates",
    ]
    .contains(&f.id.as_str())
    {
        return Err(GraphRecordError::ReservedNodeName);
    }
    if matches!(
        f.operation,
        Operation::Eval(_) | Operation::Mcp { .. } | Operation::Wait { .. }
    ) {
        let Some(value) = f.outputs.get("value") else {
            return Err(GraphRecordError::InvalidPorts("primitive value output"));
        };
        if f.outputs.len() != 1 || (!matches!(f.operation, Operation::Eval(_)) && !value.required())
        {
            return Err(GraphRecordError::InvalidPorts("primitive value output"));
        }
    }

    validate_inputs(f)
}

fn validate_inputs(f: &NodeFields) -> Result<(), GraphRecordError> {
    if matches!(f.operation, Operation::Wait { .. })
        && (f.inputs.len() != 1
            || !f.inputs.get("request").is_some_and(|p| {
                p.required()
                    && matches!(
                        p.value_type().kind(),
                        ValueTypeKind::Builtin(BuiltinType::Json)
                    )
            }))
    {
        return Err(GraphRecordError::InvalidPorts("wait request input"));
    }
    if matches!(f.operation, Operation::Mcp { .. })
        && !f.inputs.is_empty()
        && (f.inputs.len() != 1 || !f.inputs.get("arguments").is_some_and(Port::required))
    {
        return Err(GraphRecordError::InvalidPorts("MCP arguments input"));
    }
    Ok(())
}
