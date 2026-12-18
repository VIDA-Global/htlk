//! Generic constraints and deferred union inference.
use super::*;

#[derive(Default)]
struct Alternatives<'a> {
    known: BTreeSet<Vec<u8>>,
    known_types: Vec<&'a T>,
    candidates: Vec<&'a T>,
}

impl Checker<'_> {
    pub(super) fn unify(
        &mut self,
        formal: &T,
        actual: &T,
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        self.step(depth)?;
        let formal = self.deref(formal)?;
        let actual = self.deref(actual)?;
        if formal == actual {
            return Ok(());
        }

        match (formal.kind(), actual.kind()) {
            (K::Var(name), _) => self.bind(name, actual, depth),
            (_, K::Var(_)) => self.unify(&actual, &formal, depth + 1),
            (K::Union(members), _) => self.unify_union(&formal, members, &actual, depth),
            _ => self.unify_children(&formal, &actual, depth),
        }
    }

    fn bind(
        &mut self,
        name: &Identifier,
        actual: T,
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        if self.occurs(name, &actual, depth + 1)? {
            return Err(ExpressionTypeError::RecursiveGeneric);
        }
        self.bindings.insert(name.clone(), actual);
        Ok(())
    }

    fn unify_children(
        &mut self,
        formal: &T,
        actual: &T,
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        match (formal.kind(), actual.kind()) {
            (K::List(a), K::List(b)) | (K::Map(a), K::Map(b)) => self.unify(a, b, depth + 1),

            (K::Record(a), K::Record(b)) => self.unify_fields(a, b, depth),
            (K::Map(a), K::Record(b)) => {
                for (_, p) in b {
                    self.unify(a, p.value_type(), depth + 1)?;
                }
                Ok(())
            },
            (
                K::Function {
                    parameters: a,
                    returns: ar,
                },
                K::Function {
                    parameters: b,
                    returns: br,
                },
            ) => self.unify_functions(a, ar, b, br, depth),
            _ => Ok(()), // Concrete compatibility is checked after all constraints resolve.
        }
    }

    fn unify_fields(
        &mut self,
        a: &[(String, Port)],
        b: &[(String, Port)],
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        for (name, expected) in a {
            if let Some(value) = self.field(b, name)? {
                self.unify(expected.value_type(), value.value_type(), depth + 1)?;
            }
        }
        Ok(())
    }

    fn unify_functions(
        &mut self,
        a: &[Port],
        ar: &Port,
        b: &[Port],
        br: &Port,
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        if a.len() != b.len() {
            return Err(ExpressionTypeError::CallbackMismatch);
        }
        for (a, b) in a.iter().zip(b) {
            self.unify(a.value_type(), b.value_type(), depth + 1)?;
        }
        self.unify(ar.value_type(), br.value_type(), depth + 1)
    }

    fn unify_union(
        &mut self,
        formal: &T,
        members: &[T],
        actual: &T,
        depth: usize,
    ) -> Result<(), ExpressionTypeError> {
        let members = members
            .iter()
            .map(|t| self.substitute(t, depth + 1))
            .collect::<Result<Vec<_>, _>>()?;
        let arms = self.classify_alternatives(&members, depth)?;
        let remaining = self.uncovered(actual, &arms, depth)?;
        if remaining.is_empty() {
            return Ok(());
        }
        match arms.candidates.as_slice() {
            [] => Ok(()),
            [candidate] => {
                let combined = self.union(remaining)?;
                self.unify(candidate, &combined, depth + 1)
            },
            _ => self.defer(formal, actual, depth),
        }
    }

    fn defer(&mut self, formal: &T, actual: &T, depth: usize) -> Result<(), ExpressionTypeError> {
        let formal = self.copy_type(formal)?;
        let actual = self.copy_type(actual)?;
        self.deferred.try_reserve(1).map_err(allocation)?;
        self.deferred.push((formal, actual, depth));
        Ok(())
    }

    fn uncovered(
        &mut self,
        actual: &T,
        arms: &Alternatives<'_>,
        depth: usize,
    ) -> Result<Vec<T>, ExpressionTypeError> {
        let mut remaining = Vec::new();
        for value in alternatives(actual) {
            if !self.covered(value, arms, depth)? {
                remaining.push(self.copy_type(value)?);
            }
        }
        Ok(remaining)
    }

    fn classify_alternatives<'t>(
        &mut self,
        members: &'t [T],
        depth: usize,
    ) -> Result<Alternatives<'t>, ExpressionTypeError> {
        let mut arms = Alternatives::default();
        for member in members {
            self.step(depth)?;
            if has_variable(member) {
                arms.candidates.push(member);
            } else {
                arms.known_types.push(member);
                let encoded = member.encode(TypeContext::Signature, self.limits)?;
                self.account(encoded.len())?;
                arms.known.insert(encoded);
            }
        }

        Ok(arms)
    }

    fn covered(
        &mut self,
        value: &T,
        arms: &Alternatives<'_>,
        depth: usize,
    ) -> Result<bool, ExpressionTypeError> {
        let encoded = value.encode(TypeContext::Signature, self.limits)?;
        self.lookup_cost(encoded.len(), arms.known.len())?;
        if arms.known.contains(&encoded) {
            return Ok(true);
        }

        for member in &arms.known_types {
            if self.compatible(value, member, depth + 1)? == Match::Yes {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
