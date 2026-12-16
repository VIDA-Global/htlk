use super::*;

fn environment(alternatives: &[P]) -> Env {
    let mut env = Env::default();
    let value = ty(TK::Union(alternatives.iter().copied().map(t).collect()));
    env.references
        .insert(R::Input("x".parse().unwrap()), Port::new(value, true));
    env
}

#[test]
fn length_obligation_distinguishes_all_some_and_no_sized_variants() {
    let expression = expr(K::Call {
        function: FunctionId::Core(CoreFunction::Length),
        arguments: vec![input("x")],
    });
    let check = |variants: &[P]| {
        check_expression(
            &expression,
            C::Eval,
            &environment(variants),
            None,
            &Limits::default(),
        )
    };
    let sized = check(&[P::String, P::Bytes]).unwrap();
    assert_eq!(sized.result(), &port(P::Integer));
    assert!(sized.runtime_checks().is_empty());
    let mixed = check(&[P::String, P::Integer]).unwrap();
    assert_eq!(mixed.runtime_checks().len(), 1);
    assert_eq!(mixed.runtime_checks()[0].kind, Check::Length);
    assert_eq!(
        check(&[P::Integer, P::Boolean]).unwrap_err(),
        Error::OperandType
    );
}

#[test]
fn nullable_equality_is_symmetric_but_matching_union_types_still_need_operand_checks() {
    let env = environment(&[P::String, P::Null]);
    let check = |operator, left, right| {
        let expression = expr(K::Binary {
            operator,
            left: Box::new(left),
            right: Box::new(right),
        });
        check_condition(&expression, C::Eval, &env, &Limits::default())
    };
    let null = || E::literal(L::Null);
    for op in [B::Eq, B::Ne] {
        for (a, b) in [(null(), input("x")), (input("x"), null()), (null(), null())] {
            assert!(check(op, a, b).unwrap().runtime_checks().is_empty());
        }
        let mixed = check(op, input("x"), input("x")).unwrap();
        assert_eq!(mixed.checks_at(&[])[0].kind, Check::Comparison(op));
        for (a, b) in [
            (null(), E::literal(L::Integer(1))),
            (E::literal(L::Integer(1)), null()),
        ] {
            assert_eq!(check(op, a, b).unwrap_err(), Error::OperandType);
        }
    }
}

#[test]
fn library_identity_and_exact_call_arity_precede_argument_inference() {
    let mut env = Env::default();
    library(
        &mut env,
        vec![(
            "one",
            signature(&[], vec![port(P::String)], port(P::Boolean)),
        )],
    );
    for arguments in [vec![], vec![input("missing"), input("unknown")]] {
        assert_eq!(
            check_expression(
                &call("one", arguments),
                C::Eval,
                &env,
                None,
                &Limits::default()
            )
            .unwrap_err(),
            Error::Arity
        );
    }
    let lib = env.libraries.remove(&d()).unwrap();
    env.libraries.insert(Digest::from_bytes([2; 32]), lib);
    assert_eq!(
        check_expression(
            &E::literal(L::Boolean(true)),
            C::Eval,
            &env,
            None,
            &Limits::default()
        )
        .unwrap_err(),
        Error::IdentityMismatch
    );
}
