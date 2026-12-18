//! Deterministic join wiring over verified operand interfaces.
use super::*;

struct Wiring<'a> {
    roots: [&'a Scope; 2],
    aliases: [Identifier; 2],
    bound: BTreeSet<JoinEndpoint>,
    edge_ids: BTreeSet<String>,
    edges: Vec<Edge>,
}

pub(super) fn compose(
    lf: &DocumentFields,
    rf: &DocumentFields,
    join: &JoinSpec,
    l: &Limits,
) -> Result<Scope> {
    let roots = [&lf.scopes[&lf.root_scope], &rf.scopes[&rf.root_scope]];
    let aliases = [id(&join.left_alias)?, id(&join.right_alias)?];
    let mut wiring = Wiring {
        roots,
        aliases,
        bound: BTreeSet::new(),
        edge_ids: BTreeSet::new(),
        edges: Vec::new(),
    };
    wiring.connect(join)?;
    let inputs = wiring.inputs(join, l)?;
    let outputs = wiring.outputs(join, l)?;
    let nodes = wiring.nodes(lf, rf, l)?;
    let edges = wiring.edges;
    Scope::new(
        ScopeFields {
            inputs,
            outputs,
            nodes,
            edges,
            ..Default::default()
        },
        l,
    )
    .map_err(crate::diagnostic::join)
}

fn index(side: JoinOperand) -> usize {
    match side {
        JoinOperand::Left => 0,
        JoinOperand::Right => 1,
    }
}

impl Wiring<'_> {
    fn input(&self, e: &JoinEndpoint) -> Result<Port> {
        self.roots[index(e.graph)]
            .fields()
            .inputs
            .get(&e.port)
            .cloned()
            .ok_or_else(|| fail("C_JOIN", "unknown operand public input"))
    }

    fn output(&self, e: &JoinEndpoint) -> Result<Port> {
        self.roots[index(e.graph)]
            .fields()
            .outputs
            .get(&e.port)
            .cloned()
            .ok_or_else(|| fail("C_JOIN", "unknown operand public output"))
    }

    fn source(&self, e: &JoinEndpoint) -> Result<EdgeSource> {
        Ok(EdgeSource::Output {
            node: self.aliases[index(e.graph)].clone(),
            port: id(&e.port)?,
        })
    }

    fn destination(&self, e: &JoinEndpoint) -> Result<EdgeDestination> {
        Ok(EdgeDestination::Input {
            node: self.aliases[index(e.graph)].clone(),
            port: id(&e.port)?,
        })
    }

    fn connect(&mut self, join: &JoinSpec) -> Result<()> {
        for e in &join.edges {
            self.connect_edge(e)?;
        }
        Ok(())
    }

    fn connect_edge(&mut self, e: &JoinEdge) -> Result<()> {
        if e.from.graph == e.to.graph {
            return Err(fail("C_JOIN", "join edge must connect different operands"));
        }
        self.output(&e.from)?;
        self.input(&e.to)?;
        if !self.bound.insert(e.to.clone()) || !self.edge_ids.insert(e.id.clone()) {
            return Err(fail("C_JOIN", "duplicate operand input binding or edge ID"));
        }
        self.edges.push(Edge::new(
            id(&e.id)?,
            self.source(&e.from)?,
            self.destination(&e.to)?,
        ));
        Ok(())
    }

    fn inputs(&mut self, join: &JoinSpec, l: &Limits) -> Result<PortTable> {
        let mut inputs = join.inputs.iter().collect::<Vec<_>>();
        inputs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut ports = vec![];
        let mut in_names = BTreeSet::new();
        let mut counter = 0;
        for public in inputs {
            if !in_names.insert(&public.name) || public.to.is_empty() {
                return Err(fail("C_JOIN", "duplicate or empty composed input"));
            }
            let port = self.fan_out(public, &mut counter)?;
            ports.push((id(&public.name)?, port));
        }
        self.check_required()?;
        PortTable::new(ports, l).map_err(crate::diagnostic::join)
    }

    fn fan_out(&mut self, public: &JoinInput, counter: &mut usize) -> Result<Port> {
        let mut endpoints = public.to.iter().collect::<Vec<_>>();
        endpoints.sort();
        let mut port: Option<Port> = None;
        for e in endpoints {
            let target = self.input(e)?;
            if !self.bound.insert(e.clone()) {
                return Err(fail(
                    "C_JOIN",
                    "operand input is bound/exposed more than once",
                ));
            }
            port = Some(combine(port, target)?);
            self.expose(public, e, *counter)?;
            *counter += 1;
        }
        Ok(port.expect("nonempty destinations"))
    }

    fn expose(&mut self, public: &JoinInput, e: &JoinEndpoint, counter: usize) -> Result<()> {
        let generated = format!("join_in_{counter}");
        if !self.edge_ids.insert(generated.clone()) {
            return Err(fail("C_JOIN", "generated input edge ID collision"));
        }
        self.edges.push(Edge::new(
            id(&generated)?,
            EdgeSource::Input(id(&public.name)?),
            self.destination(e)?,
        ));
        Ok(())
    }

    fn check_required(&self) -> Result<()> {
        for (side, root) in [
            (JoinOperand::Left, self.roots[0]),
            (JoinOperand::Right, self.roots[1]),
        ] {
            for (name, port) in root.fields().inputs.iter() {
                if port.required()
                    && !self.bound.contains(&JoinEndpoint {
                        graph: side,
                        port: name.to_string(),
                    })
                {
                    return Err(fail(
                        "C_JOIN",
                        "required operand input is neither bound nor exposed",
                    ));
                }
            }
        }
        Ok(())
    }

    fn outputs(&mut self, join: &JoinSpec, l: &Limits) -> Result<PortTable> {
        let mut outputs = join.outputs.iter().collect::<Vec<_>>();
        outputs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut ports = vec![];
        let mut names = BTreeSet::new();
        for (i, public) in outputs.into_iter().enumerate() {
            if !names.insert(&public.name) {
                return Err(fail("C_JOIN", "duplicate composed output name"));
            }
            ports.push((id(&public.name)?, self.output(&public.from)?));
            self.publish(public, i)?;
        }
        PortTable::new(ports, l).map_err(crate::diagnostic::join)
    }

    fn publish(&mut self, public: &JoinOutput, i: usize) -> Result<()> {
        let generated = format!("join_out_{i}");
        if !self.edge_ids.insert(generated.clone()) {
            return Err(fail("C_JOIN", "generated output edge ID collision"));
        }
        self.edges.push(Edge::new(
            id(&generated)?,
            self.source(&public.from)?,
            EdgeDestination::Output(id(&public.name)?),
        ));
        Ok(())
    }

    fn nodes(&self, lf: &DocumentFields, rf: &DocumentFields, l: &Limits) -> Result<Vec<Node>> {
        let mut nodes = vec![];
        for (i, root) in self.roots.iter().enumerate() {
            let digest = if i == 0 {
                lf.root_scope
            } else {
                rf.root_scope
            };
            let mut n = NodeFields::new(self.aliases[i].clone(), Operation::Scope(digest));
            n.inputs = root.fields().inputs.clone();
            n.outputs = root.fields().outputs.clone();
            nodes.push(Node::new(n, l).map_err(crate::diagnostic::join)?);
        }
        Ok(nodes)
    }
}

fn combine(port: Option<Port>, target: Port) -> Result<Port> {
    Ok(if let Some(old) = port {
        if old.value_type() != target.value_type() {
            return Err(fail("C_JOIN", "exposed fan-out types differ"));
        }
        Port::new(
            old.value_type().clone(),
            old.required() || target.required(),
        )
    } else {
        target
    })
}
