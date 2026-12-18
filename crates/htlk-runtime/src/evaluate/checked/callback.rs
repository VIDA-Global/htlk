//! Validate the admitted callback and enclosing parameter before dispatch.
use super::*;
use crate::{ExpressionCallType as Call, ExpressionCallbackType as Callback, ValueTypeKind as K};

/// Runtime callback dispatch for analyzer-inferred call signatures.
pub trait CallbackInvocation {
    /// Invokes an admitted callback, allowing statically identified forwarding.
    ///
    /// # Errors
    /// Returns invalid arguments, actual-value failures or evaluator limits.
    fn invoke_callback_with(
        &self,
        index: usize,
        arguments: &[CallbackArgument<'_>],
        context: &(impl EvaluationContext + ?Sized),
        schemas: Option<&NativeSchemas>,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Error>;

    /// Invokes an admitted callback with ordinary value arguments.
    ///
    /// # Errors
    /// Returns invalid arguments, actual-value failures or evaluator limits.
    fn invoke_callback(
        &self,
        index: usize,
        arguments: &[V],
        context: &(impl EvaluationContext + ?Sized),
        schemas: Option<&NativeSchemas>,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Error>;
}

impl CallbackInvocation for crate::ExpressionCallType {
    /// Invokes a callback with values and/or other already admitted static
    /// callbacks. Function arguments name slots of this enclosing call, never
    /// function identities read from application values. Forwarded signatures are
    /// checked against both actual and receiving higher-order parameter types.
    ///
    /// # Errors
    /// Returns invalid slots/arity/types/presence, pending state, or shared limits.
    fn invoke_callback_with(
        &self,
        index: usize,
        arguments: &[CallbackArgument<'_>],
        context: &(impl EvaluationContext + ?Sized),
        schemas: Option<&NativeSchemas>,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Error> {
        meter.callback(|meter| {
            let invocation = prepare_forwarded_callback(self, index, arguments, schemas, meter)?;
            let result = context.call_callback_typed(
                invocation.callback,
                &invocation.boundary,
                &invocation.arguments,
                meter,
            )?;
            if matches!(result, V::Pending) {
                return Err(Error::OperandType);
            }
            port(&result, &invocation.boundary.returns, schemas, meter)?;
            port(&result, invocation.expected_return, schemas, meter)?;
            Ok(result)
        })
    }

    /// Invokes an admitted direct callback with ordinary value arguments. Enforces
    /// both the receiving parameter's function type and the callback's actual
    /// instantiated signature, including presence and variance-sensitive results.
    /// Shares the caller's meter and bounds recursive callback depth by both the
    /// expression policy and codec depth ceiling. Callback
    /// intermediates use the value ceiling; the enclosing expression owns the
    /// final output ceiling. Exact native implementation linkage remains the
    /// supplied context's responsibility.
    ///
    /// # Errors
    /// Returns unknown callback/arity, invalid or pending arguments/results,
    /// schema/type errors, or exhausted evaluator limits. This value-argument
    /// entry point does not accept higher-order callable arguments.
    fn invoke_callback(
        &self,
        argument_index: usize,
        arguments: &[V],
        context: &(impl EvaluationContext + ?Sized),
        schemas: Option<&NativeSchemas>,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<V, Error> {
        meter.callback(|meter| {
            let invocation = prepare_callback(self, argument_index, arguments, schemas, meter)?;
            let result =
                context.call_callback(invocation.callback, &invocation.arguments, meter)?;
            if matches!(result, V::Pending) {
                return Err(Error::OperandType);
            }
            port(&result, invocation.actual_return, schemas, meter)?;
            port(&result, invocation.expected_return, schemas, meter)?;
            Ok(result)
        })
    }
}

/// Arguments to checked callback invocation; callable capabilities stay separate
/// from native application values and refer only to statically admitted slots.
pub enum CallbackArgument<'a> {
    /// Borrowed native value or settled absence; pending is rejected.
    Value(&'a V),
    /// Positional function-reference argument of the enclosing native call.
    Function(usize),
}

struct ForwardedInvocation<'a> {
    callback: &'a crate::ExpressionCallbackType,
    boundary: crate::ExpressionCallType,
    arguments: Vec<EvaluationArgument>,
    expected_return: &'a Port,
}

#[inline(never)]
fn prepare_forwarded_callback<'a>(
    boundary: &'a crate::ExpressionCallType,
    index: usize,
    arguments: &[CallbackArgument<'_>],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<ForwardedInvocation<'a>, Error> {
    meter.visit(1)?;

    let Signature {
        callback,
        actual,
        expected,
        actual_return,
        expected_return,
    } = signature(boundary, index, arguments.len(), meter)?;
    let mut call = forwarded_boundary(callback, actual, actual_return, meter)?;
    let native = forward_arguments(boundary, &mut call, arguments, expected, schemas, meter)?;
    Ok(ForwardedInvocation {
        callback,
        boundary: call,
        arguments: native,
        expected_return,
    })
}

fn forwarded_boundary(
    callback: &Callback,
    actual: &[Port],
    returns: &Port,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Call, Error> {
    meter.charge(
        callback.name.as_str().len() as u64
            + (callback.expression_path.len() as u64).saturating_mul(size_of::<usize>() as u64),
    )?;
    let call = crate::ExpressionCallType {
        expression_path: callback.expression_path.clone(),
        library: callback.library,
        name: callback.name.clone(),
        parameters: actual.to_vec(),
        returns: returns.clone(),
        callbacks: Vec::new(),
    };
    Ok(call)
}

fn forward_arguments(
    boundary: &Call,
    call: &mut Call,
    arguments: &[CallbackArgument<'_>],
    expected: &[Port],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Vec<EvaluationArgument>, Error> {
    let mut native = Vec::new();
    for (position, ((argument, actual), expected)) in arguments
        .iter()
        .zip(&call.parameters)
        .zip(expected)
        .enumerate()
    {
        meter.visit(1)?;
        let argument = match argument {
            CallbackArgument::Value(value) => {
                validate_value(value, actual, expected, schemas, meter)?;
                copy_argument(value, meter)?
            },
            CallbackArgument::Function(slot) => {
                let source = forward_function(boundary, *slot, actual, expected, meter)?;
                attach(&mut call.callbacks, source, position)?
            },
        };
        native.try_reserve(1).map_err(|_| Error::AllocationFailed)?;
        native.push(argument);
    }
    Ok(native)
}

fn forward_function<'a>(
    boundary: &'a Call,
    slot: usize,
    actual: &Port,
    expected: &Port,
    meter: &mut EvaluationMeter<'_>,
) -> Result<&'a Callback, Error> {
    if !matches!(actual.value_type().kind(), K::Function { .. })
        || !matches!(expected.value_type().kind(), K::Function { .. })
    {
        return Err(Error::CallableAsValue);
    }
    let source = lookup(boundary, slot)?;
    require_callback_compatibility(&source.signature, actual.value_type(), meter)?;
    require_callback_compatibility(&source.signature, expected.value_type(), meter)?;
    meter.charge(
        (source.name.as_str().len() as u64)
            .saturating_mul(2)
            .saturating_add(
                (source.expression_path.len() as u64).saturating_mul(size_of::<usize>() as u64),
            ),
    )?;
    Ok(source)
}

fn attach(
    callbacks: &mut Vec<Callback>,
    source: &Callback,
    position: usize,
) -> Result<EvaluationArgument, Error> {
    let mut metadata = source.clone();
    metadata.argument_index = position;
    callbacks
        .try_reserve(1)
        .map_err(|_| Error::AllocationFailed)?;
    callbacks.push(metadata);
    Ok(EvaluationArgument::Function {
        library: source.library,
        name: source.name.clone(),
    })
}

fn lookup(boundary: &Call, index: usize) -> Result<&Callback, Error> {
    boundary
        .callbacks
        .binary_search_by_key(&index, |c| c.argument_index)
        .ok()
        .and_then(|i| boundary.callbacks.get(i))
        .ok_or(Error::UnknownFunction)
}

struct Signature<'a> {
    callback: &'a Callback,
    actual: &'a [Port],
    expected: &'a [Port],
    actual_return: &'a Port,
    expected_return: &'a Port,
}

fn signature<'a>(
    boundary: &'a Call,
    index: usize,
    count: usize,
    meter: &mut EvaluationMeter<'_>,
) -> Result<Signature<'a>, Error> {
    let callback = lookup(boundary, index)?;
    let expected = boundary
        .parameters
        .get(index)
        .ok_or(Error::UnresolvedType)?;
    for ty in [&callback.signature, expected.value_type()] {
        let bytes = ty.encode(crate::TypeContext::Signature, meter.program_limits())?;
        meter.charge(bytes.len() as u64)?;
    }
    let K::Function {
        parameters: actual,
        returns: actual_return,
    } = callback.signature.kind()
    else {
        return Err(Error::UnresolvedType);
    };
    let K::Function {
        parameters: expected,
        returns: expected_return,
    } = expected.value_type().kind()
    else {
        return Err(Error::UnresolvedType);
    };
    if count != actual.len() || count != expected.len() {
        return Err(Error::OperandType);
    }
    Ok(Signature {
        callback,
        actual,
        expected,
        actual_return,
        expected_return,
    })
}

fn validate_value(
    value: &V,
    actual: &Port,
    expected: &Port,
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<(), Error> {
    if matches!(value, V::Pending) {
        return Err(Error::OperandType);
    }
    actual.to_value(crate::TypeContext::Value, meter.program_limits())?;
    expected.to_value(crate::TypeContext::Value, meter.program_limits())?;
    port(value, actual, schemas, meter)?;
    port(value, expected, schemas, meter)?;
    Ok(())
}

fn copy_argument(value: &V, meter: &mut EvaluationMeter<'_>) -> Result<EvaluationArgument, Error> {
    Ok(EvaluationArgument::Value(match value {
        V::Present(value) => V::Present(meter.copy_value(value)?),
        V::Absent => V::Absent,
        V::Pending => return Err(Error::OperandType),
    }))
}

struct PreparedCallback<'a> {
    callback: &'a crate::ExpressionCallbackType,
    arguments: Vec<EvaluationArgument>,
    actual_return: &'a Port,
    expected_return: &'a Port,
}

// Admission temporaries must not remain on the recursive native invocation stack.
#[inline(never)]
fn prepare_callback<'a>(
    boundary: &'a crate::ExpressionCallType,
    index: usize,
    arguments: &[V],
    schemas: Option<&NativeSchemas>,
    meter: &mut EvaluationMeter<'_>,
) -> Result<PreparedCallback<'a>, Error> {
    meter.charge(u64::from(
        (usize::BITS - boundary.callbacks.len().leading_zeros()).max(1),
    ))?;
    let Signature {
        callback,
        actual,
        expected,
        actual_return,
        expected_return,
    } = signature(boundary, index, arguments.len(), meter)?;
    let mut native = Vec::new();
    for ((value, actual), expected) in arguments.iter().zip(actual).zip(expected) {
        meter.visit(1)?;
        validate_value(value, actual, expected, schemas, meter)?;
        native.try_reserve(1).map_err(|_| Error::AllocationFailed)?;
        native.push(copy_argument(value, meter)?);
    }
    Ok(PreparedCallback {
        callback,
        arguments: native,
        actual_return,
        expected_return,
    })
}

fn require_callback_compatibility(
    actual: &crate::ValueType,
    expected: &crate::ValueType,
    meter: &mut EvaluationMeter<'_>,
) -> Result<(), Error> {
    let report = htlk_analyzer::callback_compatibility(
        actual,
        expected,
        meter.program_limits(),
        meter.remaining_steps(),
    );
    for work in report.input_work() {
        meter.charge(work)?;
    }
    meter.charge(report.analysis_work())?;
    match report.into_result() {
        Ok(()) => Ok(()),
        Err(crate::ExpressionTypeError::UnresolvedGeneric) => Err(Error::UnresolvedType),
        Err(crate::ExpressionTypeError::CallbackMismatch) => Err(Error::OperandType),
        Err(
            crate::ExpressionTypeError::InferenceLimit
            | crate::ExpressionTypeError::LimitExceeded { .. },
        ) => Err(Error::Limit("callback signature work")),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_input_budget_failures_preserve_ordered_meter_charges() {
        let limits = Limits::default();
        let port = Port::new(crate::ValueType::builtin(crate::BuiltinType::Boolean), true);
        let signature = crate::ValueType::new(
            crate::ValueTypeKind::Function {
                parameters: vec![port.clone()],
                returns: Box::new(port),
            },
            crate::TypeContext::Signature,
            &limits,
        )
        .unwrap();
        let cost = signature
            .encode(crate::TypeContext::Signature, &limits)
            .unwrap()
            .len() as u64;
        for inputs in [1, 2] {
            let policy = EvaluatorLimits {
                max_expression_depth: 64,
                max_value_bytes: 1024,
                max_collection_visits: 1024,
                max_regex_bytes: 1024,
                max_regex_compiled_bytes: 1024,
                max_output_bytes: 1024,
                max_steps: inputs * cost - 1,
            };
            let mut meter = EvaluationMeter::new(&policy, &limits).unwrap();
            assert_eq!(
                require_callback_compatibility(&signature, &signature, &mut meter),
                Err(Error::Limit("steps"))
            );
            assert_eq!(meter.usage().steps, inputs * cost);
        }
    }
}
