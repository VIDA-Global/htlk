//! Directional compatibility, including runtime obligations and callback variance.
use super::*;
#[cfg(test)]
mod tests;
type Relation = Result<Match, ExpressionTypeError>;

impl Checker<'_> {
    pub(super) fn compatible(
        &mut self,
        actual: &T,
        expected: &T,
        depth: usize,
    ) -> Result<Match, ExpressionTypeError> {
        self.step(depth)?;
        self.charge_type(actual)?;
        self.charge_type(expected)?;
        if actual == expected {
            return Ok(Match::Yes);
        }

        match (actual.kind(), expected.kind()) {
            (K::Union(members), _) => self.source_union(members, expected, depth),
            (_, K::Union(members)) => self.target_union(actual, members, depth),
            _ => self.concrete(actual, expected, depth),
        }
    }

    // Visit all alternatives even when an earlier arm determines the outcome:
    // each comparison contributes to the work budget.
    fn source_union(&mut self, members: &[T], expected: &T, depth: usize) -> Relation {
        let results = members
            .iter()
            .map(|m| self.compatible(m, expected, depth + 1))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(if results.iter().all(|r| *r == Match::Yes) {
            Match::Yes
        } else if results.iter().all(|r| *r == Match::Never) {
            Match::Never
        } else {
            Match::Runtime
        })
    }

    fn target_union(&mut self, actual: &T, members: &[T], depth: usize) -> Relation {
        let results = members
            .iter()
            .map(|m| self.compatible(actual, m, depth + 1))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(if results.contains(&Match::Yes) {
            Match::Yes
        } else if results.contains(&Match::Runtime) {
            Match::Runtime
        } else {
            Match::Never
        })
    }

    fn concrete(&mut self, actual: &T, expected: &T, depth: usize) -> Relation {
        if self.refined_families(actual)? & self.refined_families(expected)? == 0 {
            return Ok(Match::Never);
        }
        match (actual.kind(), expected.kind()) {
            (K::Enum(a), K::Enum(b)) => self.enumerations(a, b),
            (K::Enum(_), K::Builtin(P::String)) => Ok(Match::Yes),

            (_, K::Builtin(P::Json)) => Ok(json_relation(actual)),
            (K::Builtin(P::Json), _) | (K::Schema(_), _) | (_, K::Schema(_)) => Ok(Match::Runtime),
            (K::List(a), K::List(b)) | (K::Map(a), K::Map(b)) => self.compatible(a, b, depth + 1),

            _ => self.structural(actual, expected, depth),
        }
    }

    fn enumerations(&mut self, a: &[String], b: &[String]) -> Relation {
        let mut present = 0;
        for value in a {
            self.lookup_cost(value.len(), b.len())?;
            present += usize::from(b.binary_search(value).is_ok());
        }
        Ok(if present == a.len() {
            Match::Yes
        } else if present != 0 {
            Match::Runtime
        } else {
            Match::Never
        })
    }

    fn structural(&mut self, actual: &T, expected: &T, depth: usize) -> Relation {
        match (actual.kind(), expected.kind()) {
            (K::Record(a), K::Record(b)) => self.records(a, b, depth),
            (K::Record(fields), K::Map(item)) => self.record_to_map(fields, item, depth),
            (K::Map(item), K::Record(fields)) => self.map_to_record(item, fields, depth),
            (K::Builtin(p @ (P::Error | P::Regex)), K::Record(_)) => {
                let record = self.string_record(*p)?;
                self.compatible(&record, expected, depth + 1)
            },
            (K::Record(_), K::Builtin(P::Error)) => {
                let record = self.string_record(P::Error)?;
                self.compatible(actual, &record, depth + 1)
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
            ) => self.functions(a, ar, b, br, depth),
            _ => Ok(Match::Runtime),
        }
    }

    fn string_record(&mut self, builtin: P) -> Result<T, ExpressionTypeError> {
        let names = match builtin {
            P::Error => ["code", "message"],
            P::Regex => ["pattern", "flags"],
            _ => unreachable!("expected a two-string record"),
        };
        self.make(K::Record(
            names
                .into_iter()
                .map(|n| (n.into(), Port::new(T::builtin(P::String), true)))
                .collect(),
        ))
    }

    fn records(&mut self, a: &[(String, Port)], b: &[(String, Port)], depth: usize) -> Relation {
        let mut result = Match::Yes;
        for (name, wanted) in b {
            let supplied = self.field(a, name)?;
            match self.record_field(supplied, wanted, depth)? {
                Match::Never => return Ok(Match::Never),
                Match::Runtime => result = Match::Runtime,
                Match::Yes => (),
            }
        }
        Ok(result)
    }

    fn record_field(&mut self, supplied: Option<&Port>, wanted: &Port, depth: usize) -> Relation {
        let Some(supplied) = supplied else {
            return Ok(if wanted.required() {
                Match::Never
            } else {
                Match::Runtime
            });
        };
        let relation = self.compatible(supplied.value_type(), wanted.value_type(), depth + 1)?;
        if relation == Match::Never && supplied.required() {
            return Ok(Match::Never);
        }
        if relation != Match::Yes || wanted.required() && !supplied.required() {
            return Ok(Match::Runtime);
        }
        Ok(Match::Yes)
    }

    fn record_to_map(&mut self, fields: &[(String, Port)], item: &T, depth: usize) -> Relation {
        for (_, port) in fields {
            if self.compatible(port.value_type(), item, depth + 1)? == Match::Never
                && port.required()
            {
                return Ok(Match::Never);
            }
        }
        Ok(Match::Runtime) // Record values may contain undeclared extra fields.
    }

    fn map_to_record(&mut self, item: &T, fields: &[(String, Port)], depth: usize) -> Relation {
        let mut result = Match::Yes;
        for (_, port) in fields {
            let relation = self.compatible(item, port.value_type(), depth + 1)?;
            if relation == Match::Never && port.required() {
                return Ok(Match::Never);
            }
            if relation != Match::Yes || port.required() {
                result = Match::Runtime;
            }
        }
        Ok(result)
    }

    fn functions(
        &mut self,
        a: &[Port],
        ar: &Port,
        b: &[Port],
        br: &Port,
        depth: usize,
    ) -> Relation {
        if a.len() != b.len() || br.required() && !ar.required() {
            return Ok(Match::Never);
        }
        for (actual, expected) in a.iter().zip(b) {
            if !expected.required() && actual.required()
                || self.compatible(expected.value_type(), actual.value_type(), depth + 1)?
                    != Match::Yes
            {
                return Ok(Match::Never);
            }
        }
        self.compatible(ar.value_type(), br.value_type(), depth + 1)
    }
}

fn json_relation(actual: &T) -> Match {
    match actual.kind() {
        K::Builtin(
            P::String | P::Boolean | P::Null | P::Regex | P::McpPromptResult | P::McpToolResult,
        )
        | K::Schema(_) => Match::Yes,
        _ => Match::Runtime,
    }
}
