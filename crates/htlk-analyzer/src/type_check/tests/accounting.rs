use super::*;

fn literal() -> ExpressionAnalysis {
    check_expression(
        &Expression::literal(L::Boolean(true)),
        ExpressionContext::Eval,
        &Default::default(),
        None,
        &Limits::default(),
    )
    .unwrap()
}

fn size(plan: &ExpressionAnalysis) -> usize {
    plan.stored_size(&Limits::default()).unwrap()
}

#[test]
fn the_retained_literal_and_its_boundary_must_fit_together() {
    let mut plan = literal();
    let encoded = plan
        .result
        .value_type()
        .encode(TypeContext::Signature, &Limits::default())
        .unwrap()
        .len();
    let fixed = size_of::<ExpressionAnalysis>() + size_of::<ExpressionNodeType>();
    assert_eq!(size(&plan), fixed + 2 * encoded);
    plan.boundary = Some(plan.result.clone());
    let exact = fixed + 3 * encoded;
    let mut limits = Limits {
        max_document_bytes: exact,
        ..Default::default()
    };
    assert_eq!(plan.stored_size(&limits), Ok(exact));
    for deficit in [1, 2] {
        limits.max_document_bytes = exact - deficit;
        assert_eq!(plan.stored_size(&limits), Err(InferenceLimit));
    }
}

#[test]
fn projection_and_value_obligations_retain_independent_types_paths_and_utf8_names() {
    use RuntimeTypeCheckKind::{Projection, SchemaProjection, Value};
    let mut plan = literal();
    let base = size(&plan);
    let source = plan.result.value_type().clone();
    let encoded = source
        .encode(TypeContext::Signature, &Limits::default())
        .unwrap()
        .len();
    let field = "π/~";
    let step = PathStep::Field(field.into());
    let kinds = [
        Value(plan.result.clone()),
        Projection {
            source,
            step: step.clone(),
        },
        SchemaProjection {
            schema: Digest::from_bytes([7; 32]),
            step,
        },
    ];
    let entry = size_of::<RuntimeTypeCheck>() + size_of::<usize>();
    for (kind, bytes) in kinds
        .into_iter()
        .zip([encoded, encoded + field.len(), field.len()])
    {
        plan.checks = vec![RuntimeTypeCheck {
            expression_path: vec![0],
            kind,
        }];
        assert_eq!(size(&plan) - base, entry + bytes);
    }
}

#[test]
fn forwarding_a_callback_retains_its_concrete_signature_and_original_address() {
    let mut plan = literal();
    let library = Digest::from_bytes([2; 32]);
    let signature = ty(K::Function {
        parameters: vec![plan.result.clone()],
        returns: Box::new(plan.result.clone()),
    });
    let encoded = signature
        .encode(TypeContext::Signature, &Limits::default())
        .unwrap()
        .len();
    plan.calls.push(ExpressionCallType {
        expression_path: vec![],
        library,
        name: "apply".parse().unwrap(),
        parameters: vec![Port::new(signature.clone(), true)],
        returns: plan.result.clone(),
        callbacks: vec![],
    });
    let before = size(&plan);
    plan.calls[0].callbacks.push(ExpressionCallbackType {
        expression_path: vec![0, 1, 0],
        argument_index: 0,
        library,
        name: "predicate".parse().unwrap(),
        signature,
    });
    let address = "predicate".len() + 3 * size_of::<usize>();
    assert_eq!(
        size(&plan) - before,
        size_of::<ExpressionCallbackType>() + address + encoded
    );
}
