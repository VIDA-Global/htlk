use super::*;

fn variable(name: &str) -> T {
    ty(K::Var(name.parse().unwrap()))
}

fn callback(parameters: Vec<T>, result: T) -> T {
    ty(K::Function {
        parameters: parameters.into_iter().map(|t| Port::new(t, true)).collect(),
        returns: Box::new(Port::new(result, true)),
    })
}

#[test]
fn callback_arity_precedes_binding_and_parameter_and_return_constraints_are_independent() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits::default();
    let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let formal = callback(vec![variable("a")], variable("b"));
    let extra = callback(
        vec![T::builtin(P::Integer), T::builtin(P::Float)],
        T::builtin(P::Null),
    );
    assert_eq!(
        checker.unify(&formal, &extra, 0),
        Err(ExpressionTypeError::CallbackMismatch)
    );
    assert_eq!(checker.substitute(&formal, 0).unwrap(), formal);
    let concrete = callback(vec![T::builtin(P::String)], T::builtin(P::Boolean));
    checker.unify(&formal, &concrete, 0).unwrap();
    assert_eq!(checker.substitute(&formal, 0).unwrap(), concrete);
}

#[test]
fn nested_unification_reserves_depth_for_each_child_before_binding() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits {
        max_depth: 32,
        ..Default::default()
    };
    let check = || Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let exceeded = ExpressionTypeError::LimitExceeded {
        limit: LimitKind::Depth,
        maximum: 32,
    };
    let record = |t| ty(K::Record(vec![("value".into(), Port::new(t, true))]));
    let a = variable("a");
    let text = T::builtin(P::String);
    let flag = || T::builtin(P::Boolean);
    for (formal, actual) in [
        (record(a.clone()), record(text.clone())),
        (
            callback(vec![a.clone()], flag()),
            callback(vec![text.clone()], flag()),
        ),
        (
            callback(vec![flag()], a.clone()),
            callback(vec![flag()], text.clone()),
        ),
    ] {
        let mut checker = check();
        assert_eq!(checker.unify(&formal, &actual, 31).unwrap_err(), exceeded);
        assert_eq!(checker.substitute(&a, 0).unwrap(), a);
        checker.unify(&formal, &actual, 30).unwrap();
        assert_eq!(checker.substitute(&a, 0).unwrap(), text);
    }
    let nullable = ty(K::Union(vec![a, T::builtin(P::Null)]));
    let null = T::builtin(P::Null);
    check().unify(&nullable, &null, 31).unwrap();
    assert_eq!(check().unify(&nullable, &null, 32).unwrap_err(), exceeded);
}

#[test]
fn residual_union_binding_checks_the_uncovered_arm_before_committing_it() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits {
        max_depth: 32,
        ..Default::default()
    };
    let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let nullable = |t| ty(K::Union(vec![T::builtin(P::Null), t]));
    let item = variable("item");
    let formal = nullable(item.clone());
    let actual = nullable(T::builtin(P::Integer));
    // The union arm and the recursive-binding check each descend one level.
    assert_eq!(
        checker.unify(&formal, &actual, 31),
        Err(ExpressionTypeError::LimitExceeded {
            limit: LimitKind::Depth,
            maximum: 32,
        })
    );
    assert_eq!(checker.substitute(&item, 0).unwrap(), item);
    checker.unify(&formal, &actual, 30).unwrap();
    assert_eq!(
        checker.substitute(&item, 0).unwrap(),
        T::builtin(P::Integer)
    );
}

#[test]
fn derived_container_depth_includes_the_enclosing_inference_path() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits {
        max_depth: 32,
        ..Default::default()
    };
    let leaf = variable("a");
    let name = "a".parse().unwrap();
    for container in [
        ty(K::List(Box::new(leaf.clone()))),
        ty(K::Map(Box::new(leaf.clone()))),
        ty(K::Record(vec![(
            "item".into(),
            Port::new(leaf.clone(), true),
        )])),
        ty(K::Union(vec![leaf.clone(), T::builtin(P::Null)])),
    ] {
        let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
        assert!(checker.occurs(&name, &container, 31).unwrap());
        assert_eq!(checker.substitute(&container, 31).unwrap(), container);
        let exceeded = ExpressionTypeError::LimitExceeded {
            limit: LimitKind::Depth,
            maximum: 32,
        };
        assert_eq!(checker.occurs(&name, &container, 32).unwrap_err(), exceeded);
        assert_eq!(checker.substitute(&container, 32).unwrap_err(), exceeded);
    }
}

fn signature(value: T) -> T {
    let list = ty(K::List(Box::new(value.clone())));
    let map = ty(K::Map(Box::new(value.clone())));
    let record = ty(K::Record(vec![("items".into(), Port::new(list, false))]));
    ty(K::Function {
        parameters: vec![Port::new(record, true), Port::new(map, false)],
        returns: Box::new(Port::new(
            ty(K::Union(vec![T::builtin(P::Null), value])),
            true,
        )),
    })
}

#[test]
fn substitution_preserves_callback_port_presence_and_descends_through_every_container() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits::default();
    let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let a = variable("a");
    let b = variable("b");
    let concrete = T::builtin(P::String);
    checker.unify(&a, &b, 0).unwrap();
    checker.unify(&b, &concrete, 0).unwrap();
    assert_eq!(
        checker.substitute(&signature(a), 0).unwrap(),
        signature(concrete)
    );
    let collapsed = ty(K::Union(vec![b, T::builtin(P::String)]));
    assert_eq!(
        checker.substitute(&collapsed, 0).unwrap(),
        T::builtin(P::String)
    );
}

#[test]
fn recursive_union_binding_is_rejected_through_aliases_before_changing_the_environment() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits::default();
    let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
    let a = variable("a");
    let b = variable("b");
    checker.unify(&a, &b, 0).unwrap();
    let cycle = ty(K::Union(vec![
        T::builtin(P::Null),
        ty(K::List(Box::new(a.clone()))),
    ]));
    assert_eq!(
        checker.unify(&b, &cycle, 0),
        Err(ExpressionTypeError::RecursiveGeneric)
    );
    let concrete = T::builtin(P::Integer);
    checker.unify(&b, &concrete, 0).unwrap();
    assert_eq!(checker.substitute(&a, 0).unwrap(), concrete);
}

#[test]
fn alias_traversal_charges_each_link_and_the_final_encoded_type_at_inclusive_limits() {
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits {
        max_document_bytes: 1024,
        ..Default::default()
    };
    let concrete = T::builtin(P::String);
    let bytes = concrete
        .encode(TypeContext::Signature, &limits)
        .unwrap()
        .len();
    for (links, room, accepted) in [(2, bytes, true), (1, bytes, false), (2, bytes - 1, false)] {
        let mut checker = Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits);
        checker.bindings.insert("a".parse().unwrap(), variable("b"));
        checker
            .bindings
            .insert("b".parse().unwrap(), concrete.clone());
        checker.work = limits.max_document_bytes - links;
        checker.bytes = limits.max_document_bytes - room;
        let result = checker.deref(&variable("a"));
        if accepted {
            assert_eq!(result.unwrap(), concrete);
        } else {
            assert_eq!(result, Err(InferenceLimit));
        }
    }
}
