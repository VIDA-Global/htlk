use super::*;

#[inline(never)]
pub(super) fn sequence(
    values: &[Expression],
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
) -> Result<EvaluationValue, EvaluationError> {
    let mut output = Vec::new();
    let mut size = header(values.len());
    meter.size(size)?;
    for (index, expr) in values.iter().enumerate() {
        meter.visit(1)?;
        match run(expr, env, meter, depth + 1, Some(index))? {
            EvaluationValue::Present(value) => {
                size = append(&mut output, value, size, meter)?;
            },
            EvaluationValue::Pending => return Ok(EvaluationValue::Pending),
            EvaluationValue::Absent => return Err(EvaluationError::AbsentOperand),
        }
    }
    Ok(EvaluationValue::Present(Value::Array(output)))
}

#[inline(never)]
pub(super) fn record(
    fields: &[(String, Expression)],
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
) -> Result<EvaluationValue, EvaluationError> {
    let mut output = Vec::new();
    let mut payload = 0usize;
    for (index, (key, expr)) in fields.iter().enumerate() {
        meter.visit(1)?;
        match run(expr, env, meter, depth + 1, Some(index))? {
            EvaluationValue::Present(value) => {
                payload = insert(&mut output, key, value, payload, meter)?;
            },
            EvaluationValue::Pending => return Ok(EvaluationValue::Pending),
            EvaluationValue::Absent => (),
        }
    }
    Ok(EvaluationValue::Present(Value::Map(Map::try_from_entries(
        output,
    )?)))
}

fn append(
    output: &mut Vec<Value>,
    value: Value,
    size: usize,
    meter: &mut EvaluationMeter<'_>,
) -> Result<usize, EvaluationError> {
    let size = size
        .checked_add(meter.inspect(&value)?)
        .ok_or(EvaluationError::Limit("output bytes"))?;
    meter.size(size)?;
    output.try_reserve(1).map_err(allocation)?;
    output.push(value);
    Ok(size)
}

fn insert(
    output: &mut Vec<(String, Value)>,
    key: &str,
    value: Value,
    mut payload: usize,
    meter: &mut EvaluationMeter<'_>,
) -> Result<usize, EvaluationError> {
    for n in [key.len(), header(key.len()), meter.inspect(&value)?] {
        payload = payload
            .checked_add(n)
            .ok_or(EvaluationError::Limit("output bytes"))?;
    }
    meter.size(
        payload
            .checked_add(header(output.len() + 1))
            .ok_or(EvaluationError::Limit("output bytes"))?,
    )?;
    output.try_reserve(1).map_err(allocation)?;
    output.push((meter.text(key)?, value));
    Ok(payload)
}
