//! Retain declaration alternatives separately from eligible value paths.
use super::*;
fn copy_type(ty: &T, meter: &mut EvaluationMeter<'_>) -> Result<T, Error> {
    let bytes = ty.encode(TypeContext::Value, meter.program_limits())?;
    meter.charge(bytes.len() as u64)?;
    Ok(ty.clone())
}
enum Selection<'a> {
    Present(&'a Value),
    Absent,
    Invalid,
}

pub(crate) fn project(
    value: &Value,
    ty: &T,
    path: &[PathStep],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<ResultValue, Error> {
    if let K::Schema(schema) = ty.kind() {
        return crate::schema_projection::project(
            schemas.ok_or(Error::UnresolvedType)?,
            *schema,
            value,
            path,
            meter,
        );
    }
    if let K::Union(members) = ty.kind()
        && members
            .iter()
            .any(|member| matches!(member.kind(), K::Schema(_)))
    {
        return project_schema_members(value, members, path, schemas, meter);
    }
    walk(value, ty, path, schemas, meter)
}
fn walk(
    value: &Value,
    ty: &T,
    path: &[PathStep],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<ResultValue, Error> {
    require(value, ty, schemas, meter)?;
    let mut value = value;
    // Keep nonmatching alternatives for declared-path/absence semantics, but never
    // let a descendant of a rejected outer variant become eligible again.
    let mut types = vec![(copy_type(ty, meter)?, true)];
    for (index, step) in path.iter().enumerate() {
        if schema_head(&types) {
            return project_eligible(value, &types, &path[index..], schemas, meter);
        }
        let projection = Projection {
            value,
            schemas,
            step,
        };
        let next_types = projection.children(&types, meter)?;
        match projection.choose(&types, meter)? {
            Selection::Present(next) => {
                value = next;
                types = next_types;
            }
            Selection::Absent if index + 1 == path.len() => return Ok(ResultValue::Absent),
            Selection::Absent => return Err(Error::AbsentOperand),
            Selection::Invalid => return Err(Error::InvalidProjection),
        }
    }
    meter.copy_value(value).map(ResultValue::Present)
}
fn schema_head(types: &[(T, bool)]) -> bool {
    types
        .iter()
        .any(|(ty, eligible)| *eligible && contains_schema_head(ty))
}
fn project_eligible(
    value: &Value,
    types: &[(T, bool)],
    path: &[PathStep],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<ResultValue, Error> {
    let eligible = types
        .iter()
        .filter(|(_, eligible)| *eligible)
        .map(|(ty, _)| copy_type(ty, meter))
        .collect::<Result<Vec<_>, _>>()?;
    project_schema_members(value, &eligible, path, schemas, meter)
}
fn contains_schema_head(ty: &T) -> bool {
    match ty.kind() {
        K::Schema(_) => true,
        K::Union(members) => members
            .iter()
            .any(|member| matches!(member.kind(), K::Schema(_))),
        _ => false,
    }
}
fn project_schema_members(
    value: &Value,
    members: &[T],
    path: &[PathStep],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<ResultValue, Error> {
    let mut present = None;
    let mut absent = false;
    let mut absence_error = false;
    for member in members {
        if !visit_member(value, member, schemas, meter)? {
            continue;
        }
        match project(value, member, path, schemas, meter) {
            Ok(ResultValue::Present(value)) => present = Some(value),
            Ok(ResultValue::Absent) => absent = true,
            Err(Error::InvalidProjection) => (),
            Err(Error::AbsentOperand) => absence_error = true,
            Err(error) => return Err(error),
            Ok(ResultValue::Pending) => return Err(Error::OperandType),
        }
    }
    schema_result(present, absent, absence_error)
}
fn visit_member(
    value: &Value,
    member: &T,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<bool, Error> {
    meter.visit(1)?;
    matches_type(value, member, schemas, meter, 0)
}
fn schema_result(
    present: Option<Value>,
    absent: bool,
    absence_error: bool,
) -> Result<ResultValue, Error> {
    if let Some(value) = present {
        Ok(ResultValue::Present(value))
    } else if absent {
        Ok(ResultValue::Absent)
    } else if absence_error {
        Err(Error::AbsentOperand)
    } else {
        Err(Error::InvalidProjection)
    }
}

struct Projection<'a, 's> {
    value: &'a Value,
    schemas: Option<&'s NativeSchemas>,
    step: &'s PathStep,
}
impl<'a> Projection<'a, '_> {
    fn children(
        &self,
        types: &[(T, bool)],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<Vec<(T, bool)>, Error> {
        meter.visit(1)?;
        let mut out = Vec::new();
        for (ty, eligible) in types {
            self.projected_types(ty, *eligible, &mut out, meter, 0)?;
        }
        if out.is_empty() {
            return Err(Error::InvalidProjection);
        }
        Ok(out)
    }
    fn choose(
        &self,
        types: &[(T, bool)],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<Selection<'a>, Error> {
        let mut selection = Selection::Invalid;
        for (ty, eligible) in types {
            if *eligible && matches_type(self.value, ty, self.schemas, meter, 0)? {
                selection.include(self.select(ty, meter, types.len() > 1, 0)?);
            }
        }
        Ok(selection)
    }
    fn projected_types(
        &self,
        ty: &T,
        eligible: bool,
        out: &mut Vec<(T, bool)>,
        meter: &mut EvaluationMeter<'_>,
        depth: usize,
    ) -> Result<(), Error> {
        if depth > meter.program_limits().max_depth {
            return Err(Error::Limit("projection depth"));
        }
        meter.visit(1)?;
        let eligible = eligible && matches_type(self.value, ty, self.schemas, meter, depth)?;

        match ty.kind() {
            K::Union(types) => types
                .iter()
                .try_for_each(|ty| self.projected_types(ty, eligible, out, meter, depth + 1)),
            K::Builtin(p) if *p != P::Json => {
                self.builtin_children(*p, eligible, out, meter, depth)
            }
            K::Schema(_) => Err(Error::UnresolvedType),
            _ => self.child(ty, eligible, out, meter),
        }
    }
    fn builtin_children(
        &self,
        p: P,
        eligible: bool,
        out: &mut Vec<(T, bool)>,
        meter: &mut EvaluationMeter<'_>,
        depth: usize,
    ) -> Result<(), Error> {
        if let Some(record) = crate::builtin_record_type(p, meter.program_limits())? {
            self.projected_types(&record, eligible, out, meter, depth + 1)?;
        }
        Ok(())
    }
    fn child(
        &self,
        ty: &T,
        eligible: bool,
        out: &mut Vec<(T, bool)>,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<(), Error> {
        let child = match (ty.kind(), self.step) {
            (K::Record(fields), PathStep::Field(name)) => declared_field(fields, name, meter)?,
            (K::Map(item), PathStep::Field(_)) | (K::List(item), PathStep::Index(_)) => {
                Some(item.as_ref())
            }
            (K::Builtin(P::Json), _) => Some(ty),
            _ => None,
        };
        if let Some(child) = child {
            out.try_reserve(1).map_err(|_| Error::AllocationFailed)?;
            out.push((copy_type(child, meter)?, eligible));
        }
        Ok(())
    }

    fn select(
        &self,
        ty: &T,
        meter: &mut EvaluationMeter<'_>,
        union_variant: bool,
        depth: usize,
    ) -> Result<Selection<'a>, Error> {
        if depth > meter.program_limits().max_depth {
            return Err(Error::Limit("projection depth"));
        }
        meter.charge(1)?;
        match ty.kind() {
            K::Union(types) => self.select_union(types, meter, depth),
            K::Record(fields) => self.select_record(fields, meter, union_variant),
            K::Map(_) | K::List(_) | K::Builtin(P::Json) => self.lookup(meter),
            K::Builtin(p) => self.select_builtin(*p, meter, union_variant, depth),
            K::Schema(_) => Err(Error::UnresolvedType),
            _ => Ok(Selection::Invalid),
        }
    }
    fn select_builtin(
        &self,
        p: P,
        meter: &mut EvaluationMeter<'_>,
        union_variant: bool,
        depth: usize,
    ) -> Result<Selection<'a>, Error> {
        let Some(record) = crate::builtin_record_type(p, meter.program_limits())? else {
            return Ok(Selection::Invalid);
        };
        self.select(&record, meter, union_variant, depth + 1)
    }
    fn select_union(
        &self,
        types: &[T],
        meter: &mut EvaluationMeter<'_>,
        depth: usize,
    ) -> Result<Selection<'a>, Error> {
        let mut selection = Selection::Invalid;
        for ty in types {
            meter.visit(1)?;
            if matches_type(self.value, ty, self.schemas, meter, depth + 1)? {
                selection.include(self.select(ty, meter, true, depth + 1)?);
            }
        }
        Ok(selection)
    }
    fn select_record(
        &self,
        fields: &[(String, Port)],
        meter: &mut EvaluationMeter<'_>,
        union_variant: bool,
    ) -> Result<Selection<'a>, Error> {
        let (Value::Map(map), PathStep::Field(name)) = (self.value, self.step) else {
            return Ok(Selection::Invalid);
        };
        let levels = u64::from((usize::BITS - fields.len().leading_zeros()).max(1));
        meter.charge((name.len() as u64).saturating_mul(levels))?;
        let field = fields
            .binary_search_by(|(key, _)| key.len().cmp(&name.len()).then_with(|| key.cmp(name)))
            .ok()
            .map(|i| &fields[i].1);
        let Some(field) = field else {
            return Ok(if union_variant {
                Selection::Absent
            } else {
                Selection::Invalid
            });
        };
        Ok(match map.get(name) {
            Some(value) => Selection::Present(value),
            None if !field.required() => Selection::Absent,
            None => Selection::Invalid,
        })
    }

    fn lookup(&self, meter: &mut EvaluationMeter<'_>) -> Result<Selection<'a>, Error> {
        let selected = match (self.value, self.step) {
            (Value::Map(m), PathStep::Field(name)) => {
                meter
                    .charge((name.len() as u64).saturating_mul(u64::from(
                        (usize::BITS - m.len().leading_zeros()).max(1),
                    )))?;
                m.get(name)
            }
            (Value::Array(a), PathStep::Index(i)) => {
                usize::try_from(*i).ok().and_then(|i| a.get(i))
            }
            _ => None,
        };
        Ok(match selected {
            Some(value) => Selection::Present(value),
            None => Selection::Invalid,
        })
    }
}
impl<'a> Selection<'a> {
    fn include(&mut self, next: Self) {
        match next {
            Self::Present(_) => *self = next,
            Self::Absent if matches!(self, Self::Invalid) => *self = Self::Absent,
            _ => {}
        }
    }
}
fn declared_field<'a>(
    fields: &'a [(String, Port)],
    name: &str,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Option<&'a T>, Error> {
    let mut child = None;
    for (key, port) in fields {
        meter.visit(1)?;
        meter.charge(key.len() as u64)?;
        if key == name {
            child = Some(port.value_type());
            break;
        }
    }
    Ok(child)
}
