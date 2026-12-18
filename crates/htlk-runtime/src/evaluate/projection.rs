use super::*;

pub(super) fn get(
    value: &Expression,
    path: &[PathStep],
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
) -> Evaluated {
    match run(value, env, meter, depth + 1, Some(0))? {
        EvaluationValue::Present(result) => env.project(value, &result, path, meter),
        EvaluationValue::Pending => Ok(EvaluationValue::Pending),
        EvaluationValue::Absent => Err(EvaluationError::AbsentOperand),
    }
}

pub(super) fn project(
    value: &Value,
    path: &[PathStep],
    mut origin: Option<&Expression>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<EvaluationValue, EvaluationError> {
    let mut value = value;
    for (index, step) in path.iter().enumerate() {
        meter.visit(1)?;
        let declared = declaration(origin, step, meter)?;
        match lookup(value, step, meter)? {
            Some(next) => value = next,
            None if declared.is_some() => return missing(index + 1 == path.len()),
            None => return Err(EvaluationError::InvalidProjection),
        }
        origin = declared;
    }
    Ok(EvaluationValue::Present(meter.copy_value(value)?))
}

fn missing(last: bool) -> Evaluated {
    if last {
        Ok(EvaluationValue::Absent)
    } else {
        Err(EvaluationError::AbsentOperand)
    }
}

fn declaration<'a>(
    origin: Option<&'a Expression>,
    step: &PathStep,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Option<&'a Expression>, EvaluationError> {
    let declared = match (origin.map(Expression::kind), step) {
        (Some(E::Record(fields)), PathStep::Field(name)) => {
            let levels = u64::from((usize::BITS - fields.len().leading_zeros()).max(1));
            meter.charge((name.len() as u64).saturating_mul(levels))?;
            fields
                .binary_search_by(|(key, _)| key.cmp(name))
                .ok()
                .map(|i| &fields[i].1)
        },
        (Some(E::List(items)), PathStep::Index(i)) => {
            usize::try_from(*i).ok().and_then(|i| items.get(i))
        },
        _ => None,
    };
    Ok(declared)
}

fn lookup<'a>(
    value: &'a Value,
    step: &PathStep,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Option<&'a Value>, EvaluationError> {
    Ok(match (value, step) {
        (Value::Map(m), PathStep::Field(key)) => {
            meter.charge(
                (key.len() as u64)
                    .saturating_mul(u64::from((usize::BITS - m.len().leading_zeros()).max(1))),
            )?;
            m.get(key)
        },
        (Value::Array(items), PathStep::Index(i)) => {
            usize::try_from(*i).ok().and_then(|i| items.get(i))
        },
        _ => None,
    })
}
