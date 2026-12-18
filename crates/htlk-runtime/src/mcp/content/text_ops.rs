//! Meter text work and check encoded lengths before allocation.
use super::*;
#[cfg(test)]
mod tests;

pub(super) fn join_text(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let values = array(value(arguments, 0)?)?;
    let separator = text(value(arguments, 1)?)?;
    let output = join(values, separator, meter)?;
    Ok(V::Present(meter.copy_value(&Value::Text(output))?))
}

fn join(values: &[Value], separator: &str, meter: &mut EvaluationMeter<'_>) -> Result<String, E> {
    meter.visit(values.len() as u64)?;
    let size = joined_size(values, separator)?;
    check_size(size, meter.codec_limits())?;
    meter.charge(size as u64)?;
    let mut output = String::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| E::AllocationFailed)?;
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            output.push_str(separator);
        }
        output.push_str(text(value)?);
    }
    Ok(output)
}

fn joined_size(values: &[Value], separator: &str) -> Result<usize, E> {
    let mut size = separator
        .len()
        .checked_mul(values.len().saturating_sub(1))
        .ok_or(E::Limit("joined text"))?;
    for value in values {
        size = size
            .checked_add(text(value)?.len())
            .ok_or(E::Limit("joined text"))?;
    }
    Ok(size)
}

fn check_size(size: usize, limits: &Limits) -> Result<(), E> {
    let header = match size {
        0..=23 => 1,
        24..=255 => 2,
        256..=65535 => 3,
        65536..=4294967295 => 5,
        _ => 9,
    };
    if size
        .checked_add(header)
        .is_none_or(|size| size > limits.max_document_bytes)
    {
        return Err(E::Limit("joined text"));
    }
    Ok(())
}

pub(super) fn text_contains(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let input = text(value(arguments, 0)?)?;
    let needle = text(value(arguments, 1)?)?;
    meter.charge(input.len().saturating_add(needle.len()) as u64)?;
    Ok(V::Present(Value::Bool(input.contains(needle))))
}

pub(super) fn regex_capture(
    arguments: &[A],
    _: &NativeCallContext<'_>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    let input = text(value(arguments, 0)?)?;
    let (pattern, flags, index) = capture_args(arguments)?;
    meter.charge(
        (input.len() as u64)
            .saturating_add(1)
            .saturating_mul((pattern.len() as u64).saturating_add(1))
            .saturating_mul(2),
    )?;
    let expression = crate::evaluate::compile_regex_for_match(pattern, flags, meter)?;
    capture(input, expression, index, meter)
}

fn capture_args(arguments: &[A]) -> Result<(&str, &str, usize), E> {
    let expression = value(arguments, 1)?;
    let pattern = text(field(expression, "pattern")?)?;
    let flags = text(field(expression, "flags")?)?;
    let Value::Integer(index) = value(arguments, 2)? else {
        return Err(E::OperandType);
    };
    let index = usize::try_from(*index).map_err(|_| E::InvalidProjection)?;
    Ok((pattern, flags, index))
}

fn capture(
    input: &str,
    expression: regex::Regex,
    index: usize,
    meter: &mut EvaluationMeter<'_>,
) -> Result<V, E> {
    if index >= expression.captures_len() {
        return Err(E::InvalidProjection);
    }
    let mut matches = expression.captures_iter(input);
    let first = matches.next();
    if matches.next().is_some() {
        return Err(E::OperandType);
    }
    match first.and_then(|captures| captures.get(index)) {
        Some(value) => Ok(V::Present(
            meter.copy_value(&Value::Text(value.as_str().into()))?,
        )),
        None => Ok(V::Absent),
    }
}
