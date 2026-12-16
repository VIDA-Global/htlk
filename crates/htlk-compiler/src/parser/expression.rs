use super::*;
impl Parser {
    fn qualified_head(&self) -> bool {
        matches!(self.tokens.get(self.pos + 1).map(|t| &t.value), Some(Token::Symbol(s)) if s == ".")
    }
    pub(super) fn expr(&mut self, min: u8) -> Result<Expr> {
        self.enter()?;
        let start = self.span();

        let mut left = self.prefix(&start)?;
        let mut compared = false;
        let mut chain = 0;
        while let Some((precedence, operator)) = self.operator() {
            if precedence < min {
                break;
            }
            chain += 1;
            if chain + self.depth > self.max_depth {
                return Err(fail("C_SOURCE_LIMIT", "expression chain nesting exceeded"));
            }
            if precedence == 4 {
                self.comparison(compared)?;
                compared = true;
            }
            self.pos += 1;
            let right = self.expr(precedence + 1)?;
            left = Located {
                value: ExprKind::Binary(operator, Box::new(left), Box::new(right)),
                span: self.finish(start.clone()),
            };
        }
        self.depth -= 1;
        Ok(left)
    }
    fn prefix(&mut self, start: &SourceSpan) -> Result<Expr> {
        Ok(if self.is("not") && !self.qualified_head() {
            self.pos += 1;
            Located {
                value: ExprKind::Not(Box::new(self.expr(3)?)),
                span: self.finish(start.clone()),
            }
        } else {
            self.primary()?
        })
    }
    fn operator(&self) -> Option<(u8, Op)> {
        if self.is("or") {
            Some((1, Op::Or))
        } else if self.is("and") {
            Some((2, Op::And))
        } else {
            [
                ("==", Op::Eq),
                ("!=", Op::Ne),
                ("<", Op::Lt),
                ("<=", Op::Le),
                (">", Op::Gt),
                (">=", Op::Ge),
            ]
            .into_iter()
            .find(|(s, _)| self.is(s))
            .map(|(_, o)| (4, o))
        }
    }
    fn comparison(&self, compared: bool) -> Result<()> {
        if self
            .tokens
            .get(self.pos + 1)
            .is_some_and(|t| matches!(&t.value,Token::Word(s) if s=="not"))
            && !matches!(self.tokens.get(self.pos + 2).map(|t| &t.value), Some(Token::Symbol(s)) if s == ".")
        {
            return Err(self.error("comparison operands must be primary expressions"));
        }
        if compared {
            return Err(self.error("chained comparisons are not permitted"));
        }
        Ok(())
    }
    fn primary(&mut self) -> Result<Expr> {
        let start = self.span();
        let value = self.atom()?;
        let mut e = Located {
            value,
            span: self.finish(start.clone()),
        };
        let mut suffixes = 0;
        while let Some(step) = self.step()? {
            suffixes += 1;
            if suffixes + self.depth > self.max_depth {
                return Err(fail("C_SOURCE_LIMIT", "projection chain nesting exceeded"));
            }
            e = Located {
                value: ExprKind::Get(Box::new(e), step),
                span: self.finish(start.clone()),
            };
        }
        Ok(e)
    }
    fn step(&mut self) -> Result<Option<PathStep>> {
        Ok(if self.eat(".") {
            Some(PathStep::Field(self.identifier()?))
        } else if self.eat("[") {
            let step = if matches!(
                self.tokens.get(self.pos).map(|t| &t.value),
                Some(Token::String(_))
            ) {
                PathStep::Field(self.string()?)
            } else {
                PathStep::Index(
                    self.integer()?
                        .try_into()
                        .map_err(|_| self.error("negative projection index"))?,
                )
            };
            self.expect("]")?;
            Some(step)
        } else {
            None
        })
    }
    fn atom(&mut self) -> Result<ExprKind> {
        if self.eat("(") {
            let e = self.expr(0)?;
            self.expect(")")?;
            return Ok(e.value);
        }
        if self.eat("&") {
            return Ok(ExprKind::Static(
                self.name()?.split('.').map(str::to_owned).collect(),
            ));
        }
        if self.eat("@") {
            return Ok(ExprKind::Handle(self.identifier()?));
        }
        self.collection_or_scalar()
    }
    fn collection_or_scalar(&mut self) -> Result<ExprKind> {
        if self.eat("[") {
            return Ok(ExprKind::List(self.sequence("]", |p| p.expr(0))?));
        }
        if self.eat("{") {
            return Ok(ExprKind::Record(self.sequence("}", |p| {
                let key = p.key()?;
                p.expect("=")?;
                Ok((key, p.expr(0)?))
            })?));
        }
        self.scalar()
    }
    fn scalar(&mut self) -> Result<ExprKind> {
        let token = self
            .tokens
            .get(self.pos)
            .ok_or_else(|| self.error("expected expression"))?
            .value
            .clone();
        self.pos += 1;
        Ok(match token {
            Token::String(s) | Token::TripleString(s) => {
                ExprKind::Literal(ScalarLiteral::String(s))
            }
            Token::Regex(p, f) => ExprKind::Regex(p, f),

            Token::Number(n) => self.number(&n)?,
            Token::Word(w) => self.named(w)?,
            _ => return Err(self.error("expected expression")),
        })
    }
    fn number(&self, n: &str) -> Result<ExprKind> {
        let lit = if n.contains(['.', 'e', 'E']) {
            ScalarLiteral::Float(
                FiniteFloat::new(n.parse().map_err(|_| self.error("invalid float"))?)
                    .map_err(|_| self.error("nonfinite float"))?,
            )
        } else {
            ScalarLiteral::Integer(
                n.parse()
                    .map_err(|_| self.error("integer outside signed-i64 range"))?,
            )
        };
        Ok(ExprKind::Literal(lit))
    }
    fn named(&mut self, w: String) -> Result<ExprKind> {
        Ok(match w.as_str() {
            "true" if !self.is(".") => ExprKind::Literal(ScalarLiteral::Boolean(true)),
            "false" if !self.is(".") => ExprKind::Literal(ScalarLiteral::Boolean(false)),
            "null" if !self.is(".") => ExprKind::Literal(ScalarLiteral::Null),
            _ => self.call_or_name(w)?,
        })
    }
    fn call_or_name(&mut self, w: String) -> Result<ExprKind> {
        let mut name = vec![w];
        while self.eat(".") {
            name.push(self.identifier()?);
        }
        if self.eat("(") {
            Ok(ExprKind::Call(name, self.sequence(")", |p| p.expr(0))?))
        } else {
            Ok(ExprKind::Name(name))
        }
    }
}
