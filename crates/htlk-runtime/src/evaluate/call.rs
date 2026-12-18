use super::*;
#[cfg(test)]
mod tests;

#[inline(never)]
pub(super) fn call(
    origin: &Expression,
    function: &crate::FunctionId,
    expressions: &[Expression],
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
) -> Result<EvaluationValue, EvaluationError> {
    if let crate::FunctionId::Core(core) = function {
        let value = run(&expressions[0], env, meter, depth + 1, Some(0))?;
        return core_value(*core, value, meter);
    }
    let crate::FunctionId::Library { library, name } = function else {
        return Err(EvaluationError::UnknownFunction);
    };
    let category = env
        .standard_category(*library)
        .map(|id| (id, name.as_str()));
    let Some(args) = arguments(expressions, env, meter, depth, category)? else {
        return Ok(EvaluationValue::Pending);
    };
    let result = env.call_at(origin, *library, name, &args, meter)?;
    if result == EvaluationValue::Pending {
        return Err(EvaluationError::OperandType);
    }
    if let EvaluationValue::Present(value) = &result {
        meter.inspect(value)?;
    }
    Ok(result)
}

fn core_value(
    core: CoreFunction,
    value: EvaluationValue,
    meter: &mut EvaluationMeter<'_>,
) -> Evaluated {
    if value == EvaluationValue::Pending {
        return Ok(value);
    }
    if core == CoreFunction::Present {
        return Ok(EvaluationValue::Present(Value::Bool(matches!(
            value,
            EvaluationValue::Present(_)
        ))));
    }
    let EvaluationValue::Present(value) = value else {
        return Err(EvaluationError::AbsentOperand);
    };
    length(value, meter)
}

fn length(value: Value, meter: &mut EvaluationMeter<'_>) -> Evaluated {
    let count = match &value {
        Value::Text(s) => {
            meter.charge(s.len() as u64)?;
            s.chars().count()
        },
        Value::Bytes(b) => b.len(),
        Value::Array(v) => v.len(),
        Value::Map(m) => m.len(),
        _ => return Err(EvaluationError::OperandType),
    };
    Ok(EvaluationValue::Present(Value::Integer(
        i64::try_from(count).map_err(|_| EvaluationError::Limit("length"))?,
    )))
}

fn arguments(
    expressions: &[Expression],
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
    category: Option<(&str, &str)>,
) -> Result<Option<Vec<EvaluationArgument>>, EvaluationError> {
    let mut args = Vec::new();
    for (index, expr) in expressions.iter().enumerate() {
        meter.visit(1)?;
        let selected =
            category.and_then(|(id, name)| crate::stdlib::selected_fallback(id, name, &args));
        let arg = if let Some(selected) = selected {
            EvaluationArgument::Value(EvaluationValue::Present(meter.copy_value(selected)?))
        } else if let E::FunctionRef { library, name } = expr.kind() {
            callback(*library, name, depth, meter)?
        } else {
            let value = run(expr, env, meter, depth + 1, Some(index))?;
            if value == EvaluationValue::Pending {
                return Ok(None);
            }
            EvaluationArgument::Value(value)
        };
        args.try_reserve(1).map_err(allocation)?;
        args.push(arg);
    }
    Ok(Some(args))
}

fn callback(
    library: Digest,
    name: &Identifier,
    depth: u64,
    meter: &mut EvaluationMeter<'_>,
) -> Result<EvaluationArgument, EvaluationError> {
    if depth + 1 > meter.policy.max_expression_depth {
        return Err(EvaluationError::Limit("expression depth"));
    }
    meter.charge(1 + name.as_str().len() as u64)?;
    Ok(EvaluationArgument::Function {
        library,
        name: name.clone(),
    })
}

#[inline(never)]
pub(super) fn render(
    template: &Digest,
    expressions: &[(Identifier, Expression)],
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
) -> Result<EvaluationValue, EvaluationError> {
    let template = env
        .template(template)
        .ok_or(EvaluationError::UnknownTemplate)?;
    htlk_analyzer::check_prompt_template(template, &meter.program_codec)?;
    check_parameters(template, expressions)?;
    let Some(args) = slots(template, expressions, env, meter, depth)? else {
        return Ok(EvaluationValue::Pending);
    };
    interpolate(template, args, meter)
}

fn check_parameters(
    template: &PromptTemplate,
    expressions: &[(Identifier, Expression)],
) -> Result<(), EvaluationError> {
    if template.parameters().len() != expressions.len()
        || template
            .parameters()
            .iter()
            .zip(expressions)
            .any(|((p, _), (a, _))| p != a)
    {
        return Err(EvaluationError::TemplateArguments);
    }
    Ok(())
}

fn slots<'a>(
    template: &'a PromptTemplate,
    expressions: &[(Identifier, Expression)],
    env: &impl EvaluationContext,
    meter: &mut EvaluationMeter<'_>,
    depth: u64,
) -> Result<Option<BTreeMap<&'a Identifier, String>>, EvaluationError> {
    let mut args = BTreeMap::new();
    for (index, ((name, port), (_, expr))) in
        template.parameters().iter().zip(expressions).enumerate()
    {
        meter.visit(1)?;
        let value = match run(expr, env, meter, depth + 1, Some(index))? {
            EvaluationValue::Present(v) => v,
            EvaluationValue::Pending => return Ok(None),
            EvaluationValue::Absent => return Err(EvaluationError::AbsentOperand),
        };
        let text = format_slot(port.value_type().kind(), value)?;
        args.insert(name, text);
    }
    Ok(Some(args))
}

fn format_slot(kind: &ValueTypeKind, value: Value) -> Result<String, EvaluationError> {
    Ok(match (kind, value) {
        (ValueTypeKind::Builtin(BuiltinType::String), Value::Text(s)) => s,
        (ValueTypeKind::Builtin(BuiltinType::Integer), Value::Integer(n)) => n.to_string(),
        (ValueTypeKind::Builtin(BuiltinType::Float), Value::Float(n)) => {
            // Fixed-size scratch; native floats do not pass through JSON admission.
            let mut buffer = ryu_js::Buffer::new();
            let formatted = buffer.format_finite(n.get());
            let mut text = String::new();
            text.try_reserve_exact(formatted.len())
                .map_err(allocation)?;
            text.push_str(formatted);
            text
        },
        (ValueTypeKind::Builtin(BuiltinType::Boolean), Value::Bool(v)) => v.to_string(),
        _ => return Err(EvaluationError::OperandType),
    })
}

fn interpolate(
    template: &PromptTemplate,
    args: BTreeMap<&Identifier, String>,
    meter: &mut EvaluationMeter<'_>,
) -> Evaluated {
    let mut output = String::new();
    for part in template.parts() {
        meter.visit(1)?;
        let text = match part {
            TemplatePart::Text(s) => s,
            TemplatePart::Slot(name) => args.get(name).ok_or(EvaluationError::TemplateArguments)?,
        };
        append(&mut output, text, meter)?;
    }
    Ok(EvaluationValue::Present(Value::Text(output)))
}

fn append(
    output: &mut String,
    text: &str,
    meter: &mut EvaluationMeter<'_>,
) -> Result<(), EvaluationError> {
    let size = output
        .len()
        .checked_add(text.len())
        .ok_or(EvaluationError::Limit("output bytes"))?;
    meter.size(
        size.checked_add(header(size))
            .ok_or(EvaluationError::Limit("output bytes"))?,
    )?;
    meter.charge(text.len() as u64)?;
    output.try_reserve(text.len()).map_err(allocation)?;
    output.push_str(text);
    Ok(())
}
