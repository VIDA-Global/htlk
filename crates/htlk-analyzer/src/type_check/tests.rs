use super::*;
mod accounting;
mod callbacks;
mod diagnostics;
mod generics;
mod inference;
mod projections;
mod representations;
use ExpressionTypeError::{AmbiguousGeneric, InferenceLimit};

fn ty(kind: K) -> T {
    T::new(kind, TypeContext::Signature, &Limits::default()).unwrap()
}

#[test]
fn composite_sizes_remain_exact_after_reuse_and_eviction() {
    let limits = Limits::default();
    let mut sizes = SignatureSizes::default();
    for n in (0..12).chain(0..12) {
        let port = Port::new(T::builtin(P::String), true);
        let record = ty(K::Record(vec![("x".repeat(n + 1), port)]));
        let expected = record
            .encode(TypeContext::Signature, &limits)
            .unwrap()
            .len();
        for _ in 0..2 {
            assert_eq!(sizes.measure(&record, &limits).unwrap(), expected);
        }
        assert!(sizes.recent.len() <= 8);
    }
}

#[test]
fn field_lookup_accounts_for_utf8_keys_and_tree_height_before_returning_a_port() {
    let env = ExpressionTypeEnvironment::default();
    let port = Port::new(T::builtin(P::String), true);
    let fields = ["a", "b", "c", "é"].map(|key| (key.to_owned(), port.clone()));
    // Two UTF-8 bytes plus one entry byte, over three levels for four fields.
    for (size, accepted) in [(7, false), (8, false), (9, true)] {
        let limits = Limits {
            max_document_bytes: size,
            ..Default::default()
        };
        let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
        let found = checker.field(&fields, "é");
        if accepted {
            assert_eq!(found.unwrap(), Some(&port));
            assert_eq!(checker.field(&fields, "a"), Err(InferenceLimit));
        } else {
            assert_eq!(found, Err(InferenceLimit));
        }
    }
}

#[test]
fn derived_child_paths_have_independent_inclusive_depth_and_work_limits() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits {
        max_document_bytes: 3,
        max_depth: 2,
    };
    let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let first = checker.child(&[], 7).unwrap();
    let second = checker.child(&first, 4).unwrap();
    assert_eq!(second, [7, 4]);
    assert_eq!(
        checker.child(&second, 1),
        Err(ExpressionTypeError::LimitExceeded {
            limit: LimitKind::Depth,
            maximum: 2
        })
    );
    assert_eq!(checker.child(&first, 2).unwrap(), [7, 2]);
    assert_eq!(checker.child(&[], 0), Err(InferenceLimit));
}

#[test]
fn constraints_resolve_backwards_across_multiple_generic_unions_or_report_ambiguity() {
    let limits = &Limits {
        max_document_bytes: 64 * 1024,
        ..Default::default()
    };
    let variable = |name: &str| ty(K::Var(name.parse().unwrap()));
    let pair = |a, b| Port::new(ty(K::Union(vec![variable(a), variable(b)])), true);
    let library = Digest::from_bytes([9; 32]);
    let name = || "select".parse().unwrap();
    let signature = FunctionSignature::new(
        ["a", "b", "c"].map(|s| s.parse().unwrap()).to_vec(),
        vec![
            pair("a", "b"),
            pair("b", "c"),
            Port::new(variable("c"), true),
        ],
        Port::new(variable("a"), true),
        limits,
    )
    .unwrap();
    let mut env = ExpressionTypeEnvironment::default();
    env.libraries.insert(
        library,
        Library::new(
            "fixture".into(),
            "1".into(),
            library,
            vec![(name(), signature)],
            limits,
        )
        .unwrap(),
    );
    let infer = |middle| {
        let call = Expression::new(
            E::Call {
                function: FunctionId::Library { library, name: name() },
                arguments: [L::String("selected".into()), middle, L::Boolean(true)]
                    .map(Expression::literal)
                    .to_vec(),
            },
            limits,
        )
        .unwrap();
        check_expression(&call, ExpressionContext::Eval, &env, None, limits)
    };
    // c=boolean forces b=integer, then a=string on the next pass.
    assert_eq!(
        infer(L::Integer(4)).unwrap().result(),
        &Port::new(T::builtin(P::String), true)
    );
    // A boolean second argument is already covered by c, leaving a and b ambiguous.
    assert_eq!(infer(L::Boolean(false)).unwrap_err(), AmbiguousGeneric);
}

#[test]
fn callback_budget_charges_inputs_in_order_then_the_complete_type_comparison() {
    let limits = &Limits::default();
    let actual = T::builtin(P::String);
    let size = actual.encode(TypeContext::Signature, limits).unwrap().len() as u64;
    let compare = |work| callback_compatibility(&actual, &actual, limits, work);
    let first = compare(size - 1);
    assert_eq!(first.input_work(), [size, 0]);
    assert_eq!(first.into_result(), Err(InferenceLimit));
    let walk = 2 * size + 1;
    for remaining in [0, 1, walk - 1, walk, walk + 1] {
        let report = compare(2 * size + remaining);
        assert_eq!(report.input_work(), [size, size]);
        assert_eq!(report.analysis_work(), remaining.min(walk));
        assert_eq!(
            report.into_result(),
            if remaining < walk {
                Err(InferenceLimit)
            } else {
                Ok(())
            }
        );
    }
    let unresolved = ty(K::Var("x".parse().unwrap()));
    let len = unresolved
        .encode(TypeContext::Signature, limits)
        .unwrap()
        .len() as u64;
    let report = callback_compatibility(&unresolved, &actual, limits, len);
    assert_eq!(report.input_work(), [len, 0]);
    assert_eq!(
        report.into_result(),
        Err(ExpressionTypeError::UnresolvedGeneric)
    );
}
