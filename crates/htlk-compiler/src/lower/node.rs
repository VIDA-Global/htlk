use super::*;
pub(super) type NodeInterface = (Operation, PortTable, PortTable);
type Initializers = Vec<(Identifier, Identifier)>;

impl Session<'_> {
    pub(super) fn node(&mut self, m: usize, n: &Located<AstNode>) -> Result<Node> {
        let n = &n.value;
        local_name(&n.id)?;
        let b = &n.options;
        validate_options(n, b)?;
        let interface = self.operation(m, n, b)?;
        self.build_node(m, n, b, interface)
    }

    fn build_node(
        &mut self,
        m: usize,
        n: &AstNode,
        b: &Block,
        (operation, inputs, outputs): NodeInterface,
    ) -> Result<Node> {
        let mut f = NodeFields::new(identifier(&n.id)?, operation);
        f.inputs = inputs;
        f.outputs = outputs;
        f.guard = self.condition(m, b.guard.as_ref())?;
        f.preconditions = self.condition(m, b.preconditions.as_ref())?;
        f.postconditions = self.condition(m, b.postconditions.as_ref())?;
        f.limits = self.limits(b)?;
        Node::new(f, self.l()).map_err(graph_error)
    }

    fn operation(&mut self, m: usize, n: &AstNode, b: &Block) -> Result<NodeInterface> {
        match &n.operation {
            AstOperation::ReadArtifact(t) => self.read_artifact(m, t),
            AstOperation::Inspect(query) => {
                let (inputs, outputs) = query.ports(self.l()).map_err(graph_error)?;
                Ok((Operation::Inspect(*query), inputs, outputs))
            },
            AstOperation::Eval(t, e) => self.eval(m, b, t, e),
            AstOperation::Wait(t) => self.wait(m, b, t),
            AstOperation::Use(name) => self.task(m, name),
            AstOperation::Loop => self.loop_node(m, b),
            AstOperation::Mcp(kind, server, selection) => self.mcp(*kind, server, selection, b),
        }
    }

    fn read_artifact(&mut self, m: usize, t: &Ty) -> Result<NodeInterface> {
        let ty = self.ty(m, t)?;
        let (inputs, outputs) =
            InspectionQuery::artifact_ports(ty, self.l()).map_err(graph_error)?;
        Ok((
            Operation::Inspect(InspectionQuery::ReadArtifact),
            inputs,
            outputs,
        ))
    }

    fn eval(&mut self, m: usize, b: &Block, t: &PortTy, e: &Expr) -> Result<NodeInterface> {
        Ok((
            Operation::Eval(self.expr(m, e)?),
            self.ports(m, b.inputs.as_ref())?,
            PortTable::new(vec![(identifier("value")?, self.port(m, t)?)], self.l())
                .map_err(|e| fail("C_TYPE", e))?,
        ))
    }

    fn wait(&mut self, m: usize, b: &Block, t: &Ty) -> Result<NodeInterface> {
        Ok((
            Operation::Wait {
                topic: b
                    .topic
                    .clone()
                    .ok_or_else(|| fail("C_SCOPE", "missing wait topic"))?,
                timeout_ms: b
                    .timeout_ms
                    .ok_or_else(|| fail("C_SCOPE", "missing wait timeout_ms"))?
                    .try_into()
                    .map_err(|_| fail("C_POLICY", "negative wait deadline"))?,
            },
            one_port("request", ValueType::builtin(BuiltinType::Json), self.l())?,
            one_port("value", self.ty(m, t)?, self.l())?,
        ))
    }

    fn task(&mut self, m: usize, name: &str) -> Result<NodeInterface> {
        let (_, d) = self.resolve(m, name)?;
        if !matches!(d.kind, DeclKind::Task(_)) {
            return Err(crate::diagnostic::related(
                "C_NAME",
                "use requires a task",
                &d.span,
            ));
        }
        let id = self.scope_decl(m, name)?;
        let f = self.pool.scopes[&id].fields();
        Ok((Operation::Scope(id), f.inputs.clone(), f.outputs.clone()))
    }

    fn loop_node(&mut self, m: usize, b: &Block) -> Result<NodeInterface> {
        let inputs = self.ports(m, b.inputs.as_ref())?;
        let outputs = self.ports(m, b.outputs.as_ref())?;
        let (carried, initializers) = self.carried(b, &inputs)?;
        let body = self.scope(
            m,
            b.body
                .as_deref()
                .ok_or_else(|| fail("C_LOOP", "missing body"))?,
            Some((inputs.clone(), outputs.clone(), carried)),
        )?;
        Ok((
            self.loop_operation(m, b, body, initializers)?,
            inputs,
            outputs,
        ))
    }

    fn carried(&self, b: &Block, inputs: &PortTable) -> Result<(PortTable, Initializers)> {
        let mut carried = vec![];
        let mut initializers = vec![];
        for (name, input) in b.carried.iter().flatten() {
            let p = inputs
                .get(input)
                .ok_or_else(|| fail("C_LOOP", "unknown carried initializer input"))?;
            carried.push((identifier(name)?, p.clone()));
            initializers.push((identifier(name)?, identifier(input)?));
        }
        let carried = PortTable::new(carried, self.l()).map_err(|e| fail("C_LOOP", e))?;
        Ok((carried, initializers))
    }

    fn loop_operation(
        &mut self,
        m: usize,
        b: &Block,
        body: Digest,
        initializers: Initializers,
    ) -> Result<Operation> {
        Ok(Operation::Loop {
            body,
            initializers,
            until: self.expr(
                m,
                b.until
                    .as_ref()
                    .ok_or_else(|| fail("C_LOOP", "missing until"))?,
            )?,
            max_iterations: b
                .max_iterations
                .ok_or_else(|| fail("C_LOOP", "missing max_iterations"))?
                .try_into()
                .map_err(|_| fail("C_LOOP", "negative max_iterations"))?,
        })
    }
}

fn validate_options(n: &AstNode, b: &Block) -> Result<()> {
    if b.inputs.is_some() && !matches!(n.operation, AstOperation::Eval(..) | AstOperation::Loop) {
        return Err(fail("C_SCOPE", "inputs option is legal only on eval"));
    }
    if (b.pin.is_some() || b.retry.is_some()) && !matches!(n.operation, AstOperation::Mcp(..)) {
        return Err(fail("C_MCP", "pin/retry require MCP operation"));
    }
    if (b.topic.is_some() || b.timeout_ms.is_some())
        && !matches!(n.operation, AstOperation::Wait(_))
    {
        return Err(fail("C_SCOPE", "topic/timeout_ms require wait"));
    }
    Ok(())
}
