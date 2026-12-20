use super::*;

impl Parser {
    pub(super) fn block(&mut self, role: &str) -> Result<Block> {
        self.enter()?;
        self.expect("{")?;
        let mut b = Block::default();
        let mut seen = BTreeSet::new();
        while !self.eat("}") {
            let key = self.word()?;
            if !seen.insert(key.clone()) {
                return Err(self.duplicate("duplicate block member"));
            }

            if !Self::legal(role, &key) {
                return Err(self.error("unknown block member"));
            }
            self.member(&mut b, &key)?;
        }
        if Self::required(role).iter().any(|k| !seen.contains(*k)) {
            return Err(self.error("missing required block member"));
        }
        self.depth -= 1;
        Ok(b)
    }

    fn required(role: &str) -> &'static [&'static str] {
        match role {
            "scope" => &["inputs", "outputs", "nodes", "edges"][..],
            "loop" => &[
                "inputs",
                "outputs",
                "carried",
                "body",
                "until",
                "max_iterations",
            ][..],
            "body" => &["nodes", "edges"][..],
            _ => &[][..],
        }
    }

    fn legal(role: &str, key: &str) -> bool {
        match role {
            "scope" => matches!(
                key,
                "description"
                    | "inputs"
                    | "outputs"
                    | "nodes"
                    | "edges"
                    | "preconditions"
                    | "postconditions"
                    | "limits"
            ),
            "body" => matches!(key, "nodes" | "edges"),
            "loop" => matches!(
                key,
                "description"
                    | "inputs"
                    | "outputs"
                    | "when"
                    | "preconditions"
                    | "postconditions"
                    | "limits"
                    | "carried"
                    | "body"
                    | "until"
                    | "max_iterations"
            ),
            _ => matches!(
                key,
                "description"
                    | "when"
                    | "preconditions"
                    | "postconditions"
                    | "limits"
                    | "inputs"
                    | "retry"
                    | "pin"
                    | "topic"
                    | "timeout_ms"
            ),
        }
    }

    fn member(&mut self, b: &mut Block, key: &str) -> Result<()> {
        match key {
            "limits" => self.limits().map(|v| b.limits = Some(v)),
            "retry" => self.retry().map(|v| b.retry = Some(v)),
            "body" => self.block("body").map(|v| b.body = Some(Box::new(v))),
            "nodes" => self.entries(Self::node).map(|v| b.nodes = Some(v)),
            "edges" => self.entries(Self::edge).map(|v| b.edges = Some(v)),
            _ => self.assignment(b, key),
        }
    }

    fn entries<T>(&mut self, read: fn(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        self.expect("{")?;
        let mut items = Vec::new();
        while !self.eat("}") {
            items.push(read(self)?);
        }
        Ok(items)
    }

    fn assignment(&mut self, b: &mut Block, key: &str) -> Result<()> {
        self.expect("=")?;
        match key {
            "inputs" => b.inputs = Some(self.ports(false)?),
            "outputs" => b.outputs = Some(self.ports(false)?),
            "carried" => b.carried = Some(self.carried()?),
            _ => self.option(b, key)?,
        }
        Ok(())
    }

    fn option(&mut self, b: &mut Block, key: &str) -> Result<()> {
        match key {
            "description" | "pin" | "topic" => return self.text_option(b, key),
            "timeout_ms" => b.timeout_ms = Some(self.integer()?),
            "max_iterations" => b.max_iterations = Some(self.integer()?),
            _ => return self.condition(b, key),
        }
        Ok(())
    }

    fn text_option(&mut self, b: &mut Block, key: &str) -> Result<()> {
        let value = Some(self.string()?);
        match key {
            "description" => b.description = value,
            "pin" => b.pin = value,
            _ => b.topic = value,
        }
        Ok(())
    }

    fn condition(&mut self, b: &mut Block, key: &str) -> Result<()> {
        let e = self.expr(0)?;
        match key {
            "when" => b.guard = Some(e),
            "preconditions" => b.preconditions = Some(e),
            "postconditions" => b.postconditions = Some(e),
            _ => b.until = Some(e),
        }
        Ok(())
    }

    fn limits(&mut self) -> Result<BTreeMap<String, i64>> {
        self.expect("{")?;
        let mut m = BTreeMap::new();
        while !self.eat("}") {
            let k = self.identifier()?;
            self.expect("=")?;
            let v = self.integer()?;
            if m.insert(k, v).is_some() {
                return Err(self.duplicate("duplicate limit"));
            }
        }
        Ok(m)
    }

    fn retry(&mut self) -> Result<BTreeMap<String, Expr>> {
        self.expect("{")?;
        let mut m = BTreeMap::new();
        while !self.eat("}") {
            let k = self.word()?;
            self.expect("=")?;
            let v = self.retry_value(&k)?;
            if !matches!(k.as_str(), "max_attempts" | "on" | "backoff_ms")
                || m.insert(k, v).is_some()
            {
                return Err(self.error("unknown or duplicate retry member"));
            }
        }
        if m.len() != 3 {
            return Err(self.error("incomplete retry policy"));
        }
        Ok(m)
    }

    fn carried(&mut self) -> Result<Vec<(String, String)>> {
        self.expect("{")?;
        self.sequence("}", |p| {
            let k = p.identifier()?;
            p.expect("=")?;
            p.expect("inputs")?;
            p.expect(".")?;
            Ok((k, p.identifier()?))
        })
    }

    fn node(&mut self) -> Result<Located<AstNode>> {
        let start = self.span();
        let id = self.identifier()?;
        self.expect("=")?;
        let op = self.word()?;
        let (operation, options) = self.node_operation(op)?;
        Ok(Located {
            value: AstNode { id, operation, options },
            span: self.finish(start),
        })
    }

    fn node_operation(&mut self, op: String) -> Result<(AstOperation, Block)> {
        Ok(if op == "loop" {
            (AstOperation::Loop, self.block("loop")?)
        } else {
            let operation = if op == "inspect" {
                self.inspection()?
            } else {
                self.expect("(")?;
                self.operation(&op)?
            };
            self.expect(")")?;
            let options = if self.is("{") {
                self.block("node")?
            } else {
                Block::default()
            };
            (operation, options)
        })
    }

    fn inspection(&mut self) -> Result<AstOperation> {
        use htlk_executable::InspectionQuery;
        self.expect(".")?;
        let span = self.span();
        let name = self.word()?;
        let query = InspectionQuery::parse(&name)
            .filter(|q| {
                !matches!(
                    q,
                    InspectionQuery::OpenCaller | InspectionQuery::ReadArtifact
                )
            })
            .ok_or_else(|| {
                at(
                    "unknown inspection operation",
                    span.source,
                    span.start_byte,
                    span.end_byte,
                )
            })?;
        self.expect("(")?;
        if query == InspectionQuery::OpenSnapshot && self.eat("caller") {
            return Ok(AstOperation::Inspect(InspectionQuery::OpenCaller));
        }
        if query == InspectionQuery::ReadContent && !self.is(")") {
            return self.ty().map(AstOperation::ReadArtifact);
        }
        Ok(AstOperation::Inspect(query))
    }

    fn operation(&mut self, op: &str) -> Result<AstOperation> {
        Ok(match op {
            "eval" => self.eval()?,
            "use" => AstOperation::Use(self.name()?),
            "wait" => AstOperation::Wait(self.ty()?),
            "call" | "read" | "fetch" => self.mcp(op)?,
            _ => return Err(self.error("unknown operation")),
        })
    }

    fn eval(&mut self) -> Result<AstOperation> {
        let ty = self.port_ty()?;
        self.expect(",")?;
        Ok(AstOperation::Eval(ty, self.expr(0)?))
    }

    fn mcp(&mut self, op: &str) -> Result<AstOperation> {
        self.expect("mcp")?;
        self.expect(".")?;
        let category = self.category(op)?;
        self.expect("(")?;
        let server = self.string()?;
        self.expect(",")?;
        let selection = self.string()?;
        self.expect(")")?;
        Ok(AstOperation::Mcp(category, server, selection))
    }

    fn category(&mut self, op: &str) -> Result<CatalogKind> {
        let category = self.word()?;
        Ok(match (op, category.as_str()) {
            ("call", "tool") => CatalogKind::Tool,
            ("read", "resource") => CatalogKind::Resource,
            ("read", "template") => CatalogKind::Template,
            ("fetch", "prompt") => CatalogKind::Prompt,
            _ => {
                return Err(self.error("invalid MCP operation selector"));
            },
        })
    }

    fn edge(&mut self) -> Result<Located<AstEdge>> {
        let start = self.span();
        self.expect("edge")?;
        let id = self.identifier()?;
        self.expect("{")?;
        let edge = self.edge_fields()?;
        self.finish_edge(edge, id, start)
    }

    fn edge_fields(&mut self) -> Result<EdgeFields> {
        let mut edge = EdgeFields::default();
        let mut seen = BTreeSet::new();
        while !self.eat("}") {
            let k = self.word()?;
            if !seen.insert(k.clone()) {
                return Err(self.duplicate("duplicate edge member"));
            }
            self.expect("=")?;
            self.edge_member(&mut edge, &k)?;
        }
        Ok(edge)
    }

    fn finish_edge(
        &self,
        edge: EdgeFields,
        id: String,
        start: SourceSpan,
    ) -> Result<Located<AstEdge>> {
        let EdgeFields {
            from,
            to,
            guard,
            description,
        } = edge;
        Ok(Located {
            value: AstEdge {
                id,
                from: from.ok_or_else(|| self.error("missing edge source"))?,
                to: to.ok_or_else(|| self.error("missing edge destination"))?,
                guard,
                description,
            },
            span: self.finish(start),
        })
    }

    fn edge_member(&mut self, edge: &mut EdgeFields, key: &str) -> Result<()> {
        match key {
            "from" => edge.from = Some(self.name()?.split('.').map(str::to_owned).collect()),
            "to" => edge.to = Some(self.name()?.split('.').map(str::to_owned).collect()),
            "when" => edge.guard = Some(self.expr(0)?),
            "description" => edge.description = Some(self.string()?),
            _ => return Err(self.error("unknown edge member")),
        }
        Ok(())
    }

    fn retry_value(&mut self, key: &str) -> Result<Expr> {
        let start = self.span();
        let value = match key {
            "max_attempts" => ExprKind::Literal(ScalarLiteral::Integer(self.integer()?)),
            "on" | "backoff_ms" => {
                self.expect("[")?;
                let values = self.sequence("]", |p| {
                    let item_start = p.span();
                    let literal = if key == "on" {
                        ScalarLiteral::String(p.string()?)
                    } else {
                        ScalarLiteral::Integer(p.integer()?)
                    };
                    Ok(Located::new(
                        ExprKind::Literal(literal),
                        p.finish(item_start),
                    ))
                })?;
                ExprKind::List(values)
            },
            _ => return Err(self.error("unknown retry member")),
        };
        Ok(Located::new(value, self.finish(start)))
    }
}

#[derive(Default)]
struct EdgeFields {
    from: Option<Vec<String>>,
    to: Option<Vec<String>>,
    guard: Option<Expr>,
    description: Option<String>,
}
