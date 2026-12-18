use super::*;
impl Session<'_> {
    fn category(&mut self, module: usize, alias: &str, category: &str) -> Result<Library> {
        self.standard(module, alias)?;
        let digest = self
            .compiler
            .standard
            .as_ref()
            .and_then(|bundle| bundle.members.get(category))
            .ok_or_else(|| fail("C_NAME", "unknown standard category"))?;
        let manifest = &self.compiler.config.libraries[digest];
        self.pool
            .libraries
            .entry(*digest)
            .or_insert_with(|| manifest.clone());
        Ok(manifest.clone())
    }
    fn function(&mut self, module: usize, name: &[String]) -> Result<FunctionId> {
        match name {
            [name] if name == "length" => Ok(FunctionId::Core(CoreFunction::Length)),
            [name] if name == "present" => Ok(FunctionId::Core(CoreFunction::Present)),
            [alias, middle @ .., name] => {
                let library = match middle {
                    [] => self.library(module, alias)?,
                    [category] => self.category(module, alias, category)?,
                    _ => return Err(fail("C_NAME", "invalid library namespace")),
                };
                linked_function(&library, name)
            }
            _ => Err(fail("C_NAME", "invalid pure function reference")),
        }
    }
    pub(super) fn expr(&mut self, m: usize, e: &Expr) -> Result<Expression> {
        self.enter()?;
        let result = self
            .expr_inner(m, e)
            .map_err(|error| located(error, &e.span));
        self.budget.leave();
        if let Ok(e) = &result {
            self.account(e.encode(self.l()).map_err(expression_error)?.len())?;
        }
        result
    }
    fn expr_inner(&mut self, m: usize, e: &Expr) -> Result<Expression> {
        let k = match &e.value {
            ExprKind::Name(parts) => reference(parts)?,
            ExprKind::Call(name, args) => self.call(m, name, args)?,
            ExprKind::Static(name) => self.callback(m, name)?,
            ExprKind::Handle(_) => {
                return Err(fail(
                    "C_NAME",
                    "node handles are legal only in status/error",
                ));
            }
            other => self.value(m, other)?,
        };
        Expression::new(k, self.l()).map_err(expression_error)
    }
    fn value(&mut self, m: usize, kind: &ExprKind) -> Result<ExpressionKind> {
        Ok(match kind {
            ExprKind::Literal(v) => ExpressionKind::Literal(v.clone()),
            ExprKind::Regex(p, f) => ExpressionKind::Regex {
                pattern: p.clone(),
                flags: f.clone(),
            },
            ExprKind::Get(value, step) => ExpressionKind::Get {
                value: Box::new(self.expr(m, value)?),
                path: vec![step.clone()],
            },

            ExprKind::List(items) => ExpressionKind::List(self.arguments(m, items)?),
            ExprKind::Record(fields) => return self.record(m, fields),
            other => return self.logical(m, other),
        })
    }
    fn logical(&mut self, m: usize, kind: &ExprKind) -> Result<ExpressionKind> {
        Ok(match kind {
            ExprKind::Not(e) => ExpressionKind::Not(Box::new(self.expr(m, e)?)),
            ExprKind::Binary(op, a, b) => ExpressionKind::Binary {
                operator: *op,
                left: Box::new(self.expr(m, a)?),
                right: Box::new(self.expr(m, b)?),
            },
            _ => unreachable!("non-logical expressions handled before logical lowering"),
        })
    }
    fn record(&mut self, m: usize, values: &[(String, Expr)]) -> Result<ExpressionKind> {
        let mut out = vec![];
        for (n, e) in values {
            out.push((n.clone(), self.expr(m, e)?));
        }
        Ok(ExpressionKind::Record(out))
    }
    fn callback(&mut self, m: usize, name: &[String]) -> Result<ExpressionKind> {
        let FunctionId::Library { library, name } = self.function(m, name)? else {
            return Err(fail(
                "C_NAME",
                "core function reference is not a library callback",
            ));
        };
        Ok(ExpressionKind::FunctionRef { library, name })
    }
    fn arguments(&mut self, m: usize, args: &[Expr]) -> Result<Vec<Expression>> {
        args.iter().map(|arg| self.expr(m, arg)).collect()
    }
    fn call(&mut self, m: usize, name: &[String], args: &[Expr]) -> Result<ExpressionKind> {
        if name.len() == 1 && matches!(name[0].as_str(), "status" | "error") {
            return outcome(&name[0], args);
        }
        if name == ["render"] {
            return self.render(m, args);
        }
        let function = self.function(m, name)?;
        let arguments = if let FunctionId::Library { library, .. } = &function
            && self.pool.libraries[library].library_id() == "htlk.template"
            && let Some((
                Expr {
                    value: ExprKind::Static(prompt),
                    ..
                },
                rest,
            )) = args.split_first()
        {
            self.template_arguments(m, &prompt.join("."), rest)?
        } else {
            self.arguments(m, args)?
        };
        Ok(ExpressionKind::Call {
            function,
            arguments,
        })
    }
    fn template_arguments(
        &mut self,
        m: usize,
        prompt: &str,
        rest: &[Expr],
    ) -> Result<Vec<Expression>> {
        let (_, decl) = self.resolve(m, prompt)?;
        let DeclKind::Prompt(_, text) = decl.kind else {
            return Err(fail("C_PROMPT", "expected prompt declaration"));
        };
        self.prompt(m, prompt)?;
        let literal = Expression::literal(ScalarLiteral::String(text));
        self.account(literal.encode(self.l()).map_err(expression_error)?.len())?;
        let mut lowered = vec![literal];
        lowered.extend(self.arguments(m, rest)?);
        Ok(lowered)
    }
    fn render(&mut self, m: usize, args: &[Expr]) -> Result<ExpressionKind> {
        let [
            Expr {
                value: ExprKind::Static(name),
                ..
            },
            Expr {
                value: ExprKind::Record(args),
                ..
            },
        ] = args
        else {
            return Err(fail(
                "C_PROMPT",
                "render requires static template and argument record",
            ));
        };
        let template = self.prompt(m, &name.join("."))?;
        let mut arguments = vec![];
        for (n, e) in args {
            arguments.push((identifier(n)?, self.expr(m, e)?));
        }
        Ok(ExpressionKind::Render {
            template,
            arguments,
        })
    }
}
fn linked_function(library: &Library, name: &str) -> Result<FunctionId> {
    if library.function(name).is_none() {
        return Err(fail("C_NAME", "unknown linked library function"));
    }
    Ok(FunctionId::Library {
        library: library.implementation_digest(),
        name: identifier(name)?,
    })
}
fn outcome(name: &str, args: &[Expr]) -> Result<ExpressionKind> {
    let [
        Expr {
            value: ExprKind::Handle(node),
            ..
        },
    ] = args
    else {
        return Err(fail("C_NAME", "status/error require one node handle"));
    };
    Ok(if name == "status" {
        ExpressionKind::Status(identifier(node)?)
    } else {
        ExpressionKind::Error(identifier(node)?)
    })
}
fn reference(parts: &[String]) -> Result<ExpressionKind> {
    let (source, rest) = match parts {
        [root, port, rest @ ..] if root == "inputs" => {
            (ValueReference::Input(identifier(port)?), rest)
        }
        [root, port, rest @ ..] if root == "outputs" => {
            (ValueReference::ScopeOutput(identifier(port)?), rest)
        }
        [root, port, rest @ ..] if root == "carried" => {
            (ValueReference::Carried(identifier(port)?), rest)
        }
        _ => output(parts)?,
    };
    Ok(ExpressionKind::Ref {
        source,
        path: rest.iter().cloned().map(PathStep::Field).collect(),
    })
}
fn output(parts: &[String]) -> Result<(ValueReference, &[String])> {
    Ok(match parts {
        [root, port, rest @ ..] if root == "next" => {
            (ValueReference::Next(identifier(port)?), rest)
        }
        [node, root, port, rest @ ..] if root == "outputs" => (
            ValueReference::Output {
                node: identifier(node)?,
                port: identifier(port)?,
            },
            rest,
        ),
        _ => return Err(fail("C_NAME", "invalid value reference")),
    })
}
