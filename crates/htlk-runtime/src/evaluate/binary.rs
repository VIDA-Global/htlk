use super::*;

#[inline(never)]
pub(super) fn binary(
    op: B,
    left: &Expression,
    right: &Expression,
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
) -> Result<EvaluationValue, EvaluationError> {
    let Some(left) = operand(left, env, meter, depth, 0)? else {
        return Ok(EvaluationValue::Pending);
    };
    if let Some(result) = short_circuit(op, &left)? {
        return Ok(result);
    }
    let Some(right) = operand(right, env, meter, depth, 1)? else {
        return Ok(EvaluationValue::Pending);
    };
    let order = compare(op, &left, &right, meter)?;
    apply(op, right, order)
}

fn operand(
    expr: &Expression,
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
    index: usize,
) -> Result<Option<Value>, EvaluationError> {
    match run(expr, env, meter, depth + 1, Some(index))? {
        EvaluationValue::Present(v) => Ok(Some(v)),
        EvaluationValue::Pending => Ok(None),
        EvaluationValue::Absent => Err(EvaluationError::AbsentOperand),
    }
}

fn short_circuit(op: B, left: &Value) -> Result<Option<EvaluationValue>, EvaluationError> {
    if matches!(op, B::And | B::Or) {
        let Value::Bool(value) = left else {
            return Err(EvaluationError::OperandType);
        };
        if op == B::And && !*value || op == B::Or && *value {
            return Ok(Some(EvaluationValue::Present(Value::Bool(*value))));
        }
    }
    Ok(None)
}

fn compare(
    op: B,
    left: &Value,
    right: &Value,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Option<Ordering>, EvaluationError> {
    let equal_op = matches!(op, B::Eq | B::Ne);
    let order = match (left, right) {
        (Value::Null, Value::Null) if equal_op => Some(Ordering::Equal),
        (Value::Null, _) | (_, Value::Null) if equal_op => None,
        (Value::Text(a), Value::Text(b)) => {
            meter.charge(a.len().min(b.len()) as u64)?;
            Some(a.cmp(b))
        },
        (Value::Integer(a), Value::Integer(b)) => Some(a.cmp(b)),
        (Value::Float(a), Value::Float(b)) => a.get().partial_cmp(&b.get()),
        (Value::Bool(a), Value::Bool(b)) if matches!(op, B::And | B::Or | B::Eq | B::Ne) => {
            Some(a.cmp(b))
        },
        _ => return Err(EvaluationError::OperandType),
    };
    Ok(order)
}

fn apply(op: B, right: Value, order: Option<Ordering>) -> Evaluated {
    let result = match op {
        B::And | B::Or => {
            let Value::Bool(v) = right else {
                return Err(EvaluationError::OperandType);
            };
            v
        },
        B::Eq => order == Some(Ordering::Equal),
        B::Ne => order != Some(Ordering::Equal),
        B::Lt => order == Some(Ordering::Less),
        B::Le => matches!(order, Some(Ordering::Less | Ordering::Equal)),
        B::Gt => order == Some(Ordering::Greater),
        B::Ge => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
    };
    Ok(EvaluationValue::Present(Value::Bool(result)))
}
