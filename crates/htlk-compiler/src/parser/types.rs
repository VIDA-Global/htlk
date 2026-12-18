use super::*;

impl Parser {
    pub(super) fn ports(&mut self, record: bool) -> Result<Ports> {
        self.expect("{")?;
        let mut names = BTreeSet::new();
        self.sequence("}", |p| {
            let k = if record {
                p.key()?
            } else {
                p.identifier()?
            };
            if !names.insert(k.clone()) {
                return Err(p.duplicate("duplicate decoded port/field name"));
            }
            p.expect("=")?;
            Ok((k, p.port_ty()?))
        })
    }

    pub(super) fn port_ty(&mut self) -> Result<PortTy> {
        let optional = self.eat("optional");
        if optional {
            self.expect("(")?;
        }
        let ty = self.ty()?;
        if optional {
            self.expect(")")?;
        }
        Ok(PortTy { ty, required: !optional })
    }

    pub(super) fn ty(&mut self) -> Result<Ty> {
        self.enter()?;
        let n = self.name()?;
        let ty = match n.as_str() {
            "list" | "map" => self.container(&n),
            "record" => self.ports(true).map(Ty::Record),
            "union" => self.members(Self::ty).map(Ty::Union),
            "enum" => self.members(Self::string).map(Ty::Enum),
            "optional" => Err(self.error("optional is only permitted on ports/fields")),
            _ => Ok(Ty::Name(n)),
        };
        self.depth -= 1;
        ty
    }

    fn container(&mut self, n: &str) -> Result<Ty> {
        self.expect("(")?;
        let inner = Box::new(self.ty()?);
        self.expect(")")?;
        Ok(if n == "list" {
            Ty::List(inner)
        } else {
            Ty::Map(inner)
        })
    }

    fn members<T>(&mut self, item: fn(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        self.expect("(")?;
        let mut members = vec![item(self)?];
        while self.eat(",") && !self.is(")") {
            members.push(item(self)?);
        }
        self.expect(")")?;
        Ok(members)
    }
}
