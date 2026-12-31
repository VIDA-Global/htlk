use super::*;

fn analyze(
    env: &ExpressionTypeEnvironment,
    limits: &Limits,
) -> Result<ExpressionAnalysis, ExpressionTypeError> {
    check_expression(
        &Expression::literal(L::Boolean(true)),
        ExpressionContext::Eval,
        env,
        None,
        limits,
    )
}

#[test]
fn reused_manifests_still_charge_inventory_and_require_an_exact_match() {
    let mut limits = Limits {
        max_document_bytes: 512,
        ..Default::default()
    };
    let key = Digest::from_bytes([3; 32]);
    let make = |name: String| {
        let port = Port::new(T::builtin(P::Boolean), true);
        let sig = FunctionSignature::new(vec![], vec![], port, &limits).unwrap();
        Library::new(
            name,
            "1".into(),
            key,
            vec![("flag".parse().unwrap(), sig)],
            &Limits::default(),
        )
        .unwrap()
    };
    let mut cache = super::super::accounting::Libraries::default();
    let mut env = ExpressionTypeEnvironment::default();
    env.libraries.insert(key, make("fixture".into()));
    env.validate(&limits, Some(&mut cache)).unwrap();
    env.validate(&limits, Some(&mut cache)).unwrap();
    let original = env.libraries.insert(key, make("x".repeat(512))).unwrap();
    let check_rejected = |env: &ExpressionTypeEnvironment, cache: &mut _, bounds: &Limits| {
        let cold = env.validate(bounds, None);
        assert!(cold.is_err());
        assert_eq!(env.validate(bounds, Some(cache)), cold);
    };
    check_rejected(&env, &mut cache, &limits);
    env.libraries.insert(key, original);
    for i in 0..40 {
        env.outcomes.insert(format!("outcome{i}").parse().unwrap());
    }
    check_rejected(&env, &mut cache, &limits);
    env.outcomes.clear();
    limits.max_depth = 2;
    check_rejected(&env, &mut cache, &limits);
}

#[test]
fn declaration_keys_must_match_even_when_the_expression_reads_no_values() {
    let limits = &Limits::default();
    let mut env = ExpressionTypeEnvironment::default();
    let key = Digest::from_bytes([3; 32]);
    let wrong = Digest::from_bytes([4; 32]);
    let port = Port::new(T::builtin(P::Boolean), true);
    let signature = FunctionSignature::new(vec![], vec![], port, limits).unwrap();
    let library = Library::new(
        "fixture".into(),
        "1".into(),
        key,
        vec![("flag".parse().unwrap(), signature)],
        limits,
    )
    .unwrap();
    env.libraries.insert(wrong, library.clone());
    assert_eq!(
        analyze(&env, limits),
        Err(ExpressionTypeError::IdentityMismatch)
    );
    env.libraries.clear();
    env.libraries.insert(key, library);
    let template = PromptTemplate::new(vec![], vec![], limits).unwrap();
    env.templates.insert(wrong, template.clone());
    assert_eq!(
        analyze(&env, limits),
        Err(ExpressionTypeError::IdentityMismatch)
    );
    env.templates.clear();
    env.templates
        .insert(template.digest(limits).unwrap(), template);
    assert_eq!(analyze(&env, limits).unwrap(), literal());
}

#[test]
fn reference_inventory_has_a_shared_byte_limit_independent_of_the_result() {
    let limits = Limits {
        max_document_bytes: 2048,
        ..Default::default()
    };
    let mut env = ExpressionTypeEnvironment::default();
    let expected = literal();
    assert_eq!(analyze(&env, &limits).unwrap(), expected);
    for i in 0..128 {
        let node = format!("source_number_{i}").parse().unwrap();
        let port = "output".parse().unwrap();
        env.references.insert(
            ValueReference::Output { node, port },
            expected.result.clone(),
        );
    }
    assert_eq!(
        analyze(&env, &limits),
        Err(ExpressionTypeError::LimitExceeded {
            limit: LimitKind::DocumentBytes,
            maximum: limits.max_document_bytes,
        })
    );
    assert_eq!(analyze(&env, &Limits::default()).unwrap(), expected);
}

fn literal() -> ExpressionAnalysis {
    analyze(&Default::default(), &Limits::default()).unwrap()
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
