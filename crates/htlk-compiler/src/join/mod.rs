//! Binary graph composition through public ports using ordinary scope operations.
mod wiring;
use crate::executable::cbor::Limits;
use crate::{
    CompilationSuccess, Compiler, MCPCatalogInputs,
    diagnostic::{Result, fail},
    executable::*,
    input::*,
};
use std::collections::{BTreeMap, BTreeSet};

/// One side of a binary composition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum JoinOperand {
    /// Left canonical input.
    Left,
    /// Right canonical input.
    Right,
}

/// An operand's public port; never an internal node endpoint.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct JoinEndpoint {
    /// Selected operand.
    pub graph: JoinOperand,
    /// Public port name.
    pub port: String,
}

/// An authored cross-operand output-to-input binding.
#[derive(Clone, Debug)]
pub struct JoinEdge {
    /// Local edge ID.
    pub id: String,
    /// Operand public output.
    pub from: JoinEndpoint,
    /// Other operand public input.
    pub to: JoinEndpoint,
}

/// A composed public input and its whole-value fan-out destinations.
#[derive(Clone, Debug)]
pub struct JoinInput {
    /// New public input name.
    pub name: String,
    /// Nonempty operand-input destinations.
    pub to: Vec<JoinEndpoint>,
}

/// A composed public output.
#[derive(Clone, Debug)]
pub struct JoinOutput {
    /// New public output name.
    pub name: String,
    /// Selected operand public output.
    pub from: JoinEndpoint,
}

/// Closed binary graph composition request.
#[derive(Clone, Debug)]
pub struct JoinSpec {
    /// Qualified resulting graph ID.
    pub id: String,
    /// Left wrapper node ID.
    pub left_alias: String,
    /// Right wrapper node ID.
    pub right_alias: String,
    /// Cross-operand value edges.
    pub edges: Vec<JoinEdge>,
    /// Exposed composed inputs.
    pub inputs: Vec<JoinInput>,
    /// Exposed composed outputs.
    pub outputs: Vec<JoinOutput>,
}

impl JoinSpec {
    /// Parses bounded duplicate-aware JSON with closed request/endpoint shapes.
    ///
    /// # Errors
    /// Rejects unknown/duplicate fields, malformed endpoints and JSON limits.
    pub fn from_json(bytes: &[u8], limits: &Limits) -> Result<Self> {
        let doc = JsonDocument::new(bytes, limits).map_err(crate::diagnostic::join)?;
        Self::parse(doc.value()).map_err(|mut e| {
            for d in &mut e.diagnostics {
                d.code = "C_JOIN".into();
            }
            e
        })
    }

    fn parse(v: &cbor::Value) -> Result<Self> {
        let m = closed(
            v,
            &[
                "id",
                "left_alias",
                "right_alias",
                "edges",
                "inputs",
                "outputs",
            ],
            &[],
        )?;

        let edges = items(m, "edges", parse_edge)?;
        let inputs = items(m, "inputs", parse_input)?;
        let outputs = items(m, "outputs", parse_output)?;
        Ok(Self {
            id: string(m, "id")?,
            left_alias: string(m, "left_alias")?,
            right_alias: string(m, "right_alias")?,
            edges,
            inputs,
            outputs,
        })
    }
}

fn string(m: &cbor::Map, key: &str) -> Result<String> {
    Ok(text(field(m, key)?)?.into())
}

fn items<T>(m: &cbor::Map, key: &str, parse: fn(&cbor::Value) -> Result<T>) -> Result<Vec<T>> {
    array(field(m, key)?)?.iter().map(parse).collect()
}

fn parse_edge(v: &cbor::Value) -> Result<JoinEdge> {
    let e = closed(v, &["id", "from", "to"], &[])?;
    Ok(JoinEdge {
        id: text(field(e, "id")?)?.into(),
        from: endpoint(field(e, "from")?)?,
        to: endpoint(field(e, "to")?)?,
    })
}

fn parse_input(v: &cbor::Value) -> Result<JoinInput> {
    let e = closed(v, &["name", "to"], &[])?;
    Ok(JoinInput {
        name: text(field(e, "name")?)?.into(),
        to: array(field(e, "to")?)?
            .iter()
            .map(endpoint)
            .collect::<Result<_>>()?,
    })
}

fn parse_output(v: &cbor::Value) -> Result<JoinOutput> {
    let e = closed(v, &["name", "from"], &[])?;
    Ok(JoinOutput {
        name: text(field(e, "name")?)?.into(),
        from: endpoint(field(e, "from")?)?,
    })
}

fn endpoint(v: &cbor::Value) -> Result<JoinEndpoint> {
    let m = closed(v, &["graph", "port"], &[])?;
    let graph = match text(field(m, "graph")?)? {
        "left" => JoinOperand::Left,
        "right" => JoinOperand::Right,
        _ => return Err(fail("C_JOIN", "endpoint graph must be left or right")),
    };
    Ok(JoinEndpoint {
        graph,
        port: text(field(m, "port")?)?.into(),
    })
}

fn id(s: &str) -> Result<Identifier> {
    s.parse().map_err(crate::diagnostic::join)
}

fn merge<K: Ord + Clone, V: PartialEq + Clone>(
    out: &mut BTreeMap<K, V>,
    other: &BTreeMap<K, V>,
) -> Result<()> {
    for (k, v) in other {
        if out.get(k).is_some_and(|old| old != v) {
            return Err(fail("C_JOIN", "conflicting operand table entries"));
        }
        out.insert(k.clone(), v.clone());
    }
    Ok(())
}

impl Compiler {
    /// Revalidates two self-contained operands and composes only their public ports.
    ///
    /// # Errors
    /// Returns operand admission, join binding/name/conflict or complete composed
    /// graph diagnostics. Failure never returns a partially joined executable.
    pub fn join_graphs(
        &self,
        left: &CanonicalDocument,
        right: &CanonicalDocument,
        join: &JoinSpec,
        catalogs: &MCPCatalogInputs,
    ) -> Result<CompilationSuccess> {
        self.check_operands(left, right, catalogs)?;
        self.check_work(join)?;
        let l = &self.config.limits;
        let lf = left.fields();
        let rf = right.fields();
        let scope = wiring::compose(lf, rf, join, l)?;
        let document = combined(lf, rf, join, scope, l)?;
        self.compile_document(document, catalogs).map_err(|mut e| {
            for d in &mut e.diagnostics {
                d.message = format!("composed result: {}", d.message);
            }
            e
        })
    }

    fn check_operands(
        &self,
        left: &CanonicalDocument,
        right: &CanonicalDocument,
        catalogs: &MCPCatalogInputs,
    ) -> Result<()> {
        let l = &self.config.limits;
        let operand_bytes = left
            .encode(l)
            .map_err(crate::diagnostic::serialization)?
            .len()
            .saturating_add(
                right
                    .encode(l)
                    .map_err(crate::diagnostic::serialization)?
                    .len(),
            );
        if operand_bytes > self.config.frontend.max_intermediate_bytes {
            return Err(fail(
                "C_SOURCE_LIMIT",
                "join operands exceed intermediate construction limit",
            ));
        }
        for (label, document) in [("left", left), ("right", right)] {
            self.compile_document(document.clone(), catalogs)
                .map_err(|mut e| {
                    for d in &mut e.diagnostics {
                        d.message = format!("{label} operand: {}", d.message);
                    }
                    e
                })?;
        }
        Ok(())
    }

    fn check_work(&self, join: &JoinSpec) -> Result<()> {
        let work = join
            .edges
            .len()
            .checked_add(join.outputs.len())
            .and_then(|n| {
                join.inputs
                    .iter()
                    .try_fold(n, |n, i| n.checked_add(i.to.len() + 1))
            })
            .ok_or_else(|| fail("C_SOURCE_LIMIT", "join work overflow"))?;
        if work > self.config.frontend.max_work {
            return Err(fail("C_SOURCE_LIMIT", "join work limit exceeded"));
        }
        if join.left_alias == join.right_alias {
            return Err(fail("C_JOIN", "operand aliases must be distinct"));
        }
        Ok(())
    }
}

fn combined(
    lf: &DocumentFields,
    rf: &DocumentFields,
    join: &JoinSpec,
    scope: Scope,
    l: &Limits,
) -> Result<CanonicalDocument> {
    let digest = scope.digest(l).map_err(crate::diagnostic::serialization)?;
    let mut fields = lf.clone();
    merge(&mut fields.scopes, &rf.scopes)?;
    merge(&mut fields.templates, &rf.templates)?;
    merge(&mut fields.bindings, &rf.bindings)?;
    merge(&mut fields.libraries, &rf.libraries)?;
    merge(&mut fields.schema_uris, &rf.schema_uris)?;
    merge(&mut fields.documents, &rf.documents)?;
    fields.graph_id = join.id.clone();
    fields.root_scope = digest;
    fields.scopes.insert(digest, scope);
    CanonicalDocument::new(fields, l).map_err(crate::diagnostic::join)
}
