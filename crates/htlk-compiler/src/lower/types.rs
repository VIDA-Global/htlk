use super::*;

impl Session<'_> {
    pub fn ty(&mut self, module: usize, t: &Ty) -> Result<ValueType> {
        self.enter()?;
        let result = self.lower_type(module, t);
        self.budget.leave();
        if let Ok(t) = &result {
            self.account(
                t.encode(TypeContext::Value, self.l())
                    .map_err(type_error)?
                    .len(),
            )?;
        }
        result
    }

    fn lower_type(&mut self, module: usize, t: &Ty) -> Result<ValueType> {
        let kind = match t {
            Ty::Name(n) => return self.named_type(module, n),
            Ty::List(t) => ValueTypeKind::List(Box::new(self.ty(module, t)?)),
            Ty::Map(t) => ValueTypeKind::Map(Box::new(self.ty(module, t)?)),
            Ty::Union(ts) => ValueTypeKind::Union(
                ts.iter()
                    .map(|t| self.ty(module, t))
                    .collect::<Result<_>>()?,
            ),
            Ty::Enum(values) => ValueTypeKind::Enum(values.clone()),
            Ty::Record(fields) => return self.record_type(module, fields),
        };
        self.make_type(kind)
    }

    fn record_type(&mut self, module: usize, fields: &[(String, PortTy)]) -> Result<ValueType> {
        let mut out = vec![];
        for (n, p) in fields {
            out.push((n.clone(), self.port(module, p)?));
        }
        self.make_type(ValueTypeKind::Record(out))
    }

    fn named_type(&mut self, module: usize, n: &str) -> Result<ValueType> {
        if let Some(b) = builtin(n) {
            Ok(ValueType::builtin(b))
        } else {
            let (m, d) = self.resolve(module, n)?;
            let DeclKind::Type(t) = d.kind else {
                return Err(crate::diagnostic::related(
                    "C_NAME",
                    "expected type declaration",
                    &d.span,
                ));
            };
            let key = (m, d.name.clone());
            if let Some(t) = self.types.get(&key) {
                Ok(t.clone())
            } else {
                if !self.active.insert(key.clone()) {
                    return Err(located(fail("C_TYPE", "type alias cycle"), &d.span));
                }
                let t = self.ty(m, &t)?;
                self.active.remove(&key);
                self.types.insert(key, t.clone());
                Ok(t)
            }
        }
    }

    pub(super) fn make_type(&self, k: ValueTypeKind) -> Result<ValueType> {
        ValueType::new(k, TypeContext::Value, self.l()).map_err(type_error)
    }

    pub(super) fn port(&mut self, m: usize, p: &PortTy) -> Result<Port> {
        Ok(Port::new(self.ty(m, &p.ty)?, p.required))
    }

    pub(super) fn ports(&mut self, m: usize, ports: Option<&Ports>) -> Result<PortTable> {
        let mut out = vec![];
        for (n, p) in ports.into_iter().flatten() {
            out.push((identifier(n)?, self.port(m, p)?));
        }
        PortTable::new(out, self.l()).map_err(graph_error)
    }
}
