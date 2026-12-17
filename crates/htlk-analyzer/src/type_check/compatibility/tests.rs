//! The compiler must distinguish static rejection from a checked runtime boundary.
use crate::{
    ExpressionTypeEnvironment, ExpressionTypeError, RuntimeTypeCheck, RuntimeTypeCheckKind,
    callback_compatibility, check_expression,
};
use htlk_executable::{
    BuiltinType as B, Expression, ExpressionContext, ExpressionKind, Port, TypeContext,
    ValueReference, ValueType as Ty, ValueTypeKind as Kind, cbor::Limits,
};

#[derive(Debug)]
enum Admission {
    Static,
    Checked,
    Disjoint,
}
use Admission::*;

fn ty(kind: Kind) -> Ty {
    Ty::new(kind, TypeContext::Signature, &Limits::default()).unwrap()
}

fn boundary(actual: Ty, expected: Ty, admission: Admission) {
    let limits = Limits::default();
    let source = ValueReference::Input("data".parse().unwrap());
    let mut env = ExpressionTypeEnvironment::default();
    let input = Port::new(actual, true);
    env.references.insert(source.clone(), input.clone());
    let expression = Expression::new(
        ExpressionKind::Ref {
            source,
            path: vec![],
        },
        &limits,
    )
    .unwrap();
    let expected = Port::new(expected, true);
    let result = check_expression(
        &expression,
        ExpressionContext::Preconditions,
        &env,
        Some(&expected),
        &limits,
    );
    let checks = match admission {
        Disjoint => {
            assert_eq!(result.unwrap_err(), ExpressionTypeError::TypeMismatch);
            return;
        }
        Static => vec![],
        Checked => vec![RuntimeTypeCheck {
            expression_path: vec![],
            kind: RuntimeTypeCheckKind::Value(expected.clone()),
        }],
    };
    let report = result.unwrap();
    assert_eq!(report.result(), &input);
    assert_eq!(report.boundary(), Some(&expected));
    assert_eq!(report.runtime_checks(), checks, "{input:?} → {expected:?}");
}

fn choices(values: &[&str]) -> Ty {
    ty(Kind::Enum(values.iter().map(|s| (*s).to_owned()).collect()))
}

#[test]
fn error_and_regex_records_have_distinct_required_string_fields() {
    let error = Ty::builtin(B::Error);
    let regex = Ty::builtin(B::Regex);
    for name in ["code", "message"] {
        boundary(error.clone(), record(name, B::String, true), Static);
        boundary(error.clone(), record(name, B::Integer, true), Disjoint);
        boundary(record(name, B::String, true), error.clone(), Disjoint);
    }
    for name in ["pattern", "flags"] {
        boundary(regex.clone(), record(name, B::String, true), Static);
        boundary(error.clone(), record(name, B::String, true), Disjoint);
    }
}

#[test]
fn enum_intersection_requires_checking_only_for_partial_overlap() {
    let allowed = choices(&["blue", "green"]);
    boundary(choices(&["green"]), allowed.clone(), Static);
    boundary(choices(&["red", "green"]), allowed.clone(), Checked);
    boundary(choices(&["red"]), allowed, Disjoint);
}

#[test]
fn unions_distinguish_every_some_and_no_compatible_alternatives() {
    let string = Ty::builtin(B::String);
    let boolean = Ty::builtin(B::Boolean);
    let integer = Ty::builtin(B::Integer);
    let either = ty(Kind::Union(vec![string.clone(), boolean.clone()]));
    boundary(either.clone(), Ty::builtin(B::Json), Static);
    boundary(either.clone(), boolean.clone(), Checked);
    boundary(either.clone(), integer.clone(), Disjoint);
    boundary(string.clone(), either, Static);
    let limited = ty(Kind::Union(vec![choices(&["red"]), boolean]));
    boundary(string, limited.clone(), Checked);
    boundary(integer, limited, Disjoint);
}

fn record(name: &str, value: B, required: bool) -> Ty {
    ty(Kind::Record(vec![(
        name.into(),
        Port::new(Ty::builtin(value), required),
    )]))
}

#[test]
fn record_presence_and_field_type_are_independent_constraints() {
    let required = record("id", B::Integer, true);
    let optional = record("id", B::Integer, false);
    let other = record("extra", B::Boolean, true);
    boundary(other.clone(), required.clone(), Disjoint);
    boundary(other, optional.clone(), Checked);
    boundary(required.clone(), optional.clone(), Static);
    boundary(optional.clone(), required.clone(), Checked);
    boundary(record("id", B::Boolean, true), optional.clone(), Disjoint);
    boundary(record("id", B::Boolean, false), optional, Checked);
    boundary(record("id", B::Json, true), required, Checked);
}

#[test]
fn maps_constrain_extra_keys_but_cannot_promise_a_required_key() {
    let strings = ty(Kind::Map(Box::new(Ty::builtin(B::String))));
    for (value, required, to_map, from_map) in [
        (B::String, false, Checked, Static),
        (B::String, true, Checked, Checked),
        (B::Boolean, false, Checked, Checked),
        (B::Boolean, true, Disjoint, Disjoint),
    ] {
        let shape = record("name", value, required);
        boundary(shape.clone(), strings.clone(), to_map);
        boundary(strings.clone(), shape, from_map);
    }
}

fn callback(parameters: Vec<Port>, required: bool) -> Ty {
    ty(Kind::Function {
        parameters,
        returns: Box::new(Port::new(Ty::builtin(B::String), required)),
    })
}

#[test]
fn directional_comparisons_respect_the_remaining_depth_of_the_enclosing_type() {
    use super::{Checker, LimitKind};
    let env = ExpressionTypeEnvironment::default();
    let limits = Limits::default();
    let max = limits.max_depth;
    let compare = |a: &Ty, b: &Ty, depth| {
        Checker::new(ExpressionContext::Eval, &env, Default::default(), &limits)
            .compatible(a, b, depth)
    };
    let string = Ty::builtin(B::String);
    let either = ty(Kind::Union(vec![string.clone(), Ty::builtin(B::Boolean)]));
    let strings = ty(Kind::Map(Box::new(string.clone())));
    let required = record("id", B::String, true);
    let optional = record("id", B::String, false);
    let strict = callback(vec![Port::new(string.clone(), true)], true);
    let relaxed = callback(vec![Port::new(string.clone(), false)], true);
    let list = ty(Kind::List(Box::new(string.clone())));
    let restricted = ty(Kind::List(Box::new(choices(&["ok"]))));
    let error = Ty::builtin(B::Error);
    let fields = ty(Kind::Record(
        ["code", "message"]
            .map(|name| (name.into(), Port::new(string.clone(), true)))
            .into(),
    ));
    // A disjoint input ends comparison before the return port can consume depth.
    let boolean = callback(vec![Port::new(Ty::builtin(B::Boolean), true)], true);
    assert!(matches!(
        compare(&strict, &boolean, max - 1),
        Ok(super::Match::Never)
    ));
    for (a, b) in [
        (&error, &fields),
        (&fields, &error),
        (&strict, &boolean),
        (&string, &either),
        (&either, &string),
        (&required, &optional),
        (&strings, &required),
        (&required, &strings),
        (&relaxed, &strict),
        (&restricted, &list),
        (&callback(vec![], true), &callback(vec![], false)),
    ] {
        assert!(compare(a, b, max - 1).is_ok());
        assert!(matches!(compare(a, b, max),
            Err(ExpressionTypeError::LimitExceeded { limit: LimitKind::Depth, maximum }) if maximum == max
        ));
    }
    assert!(compare(&string, &string, max).is_ok());
}

#[test]
fn unresolved_generics_inside_callback_inputs_and_results_preclude_compatibility() {
    let var = ty(Kind::Var("item".parse().unwrap()));
    let collection = ty(Kind::List(Box::new(ty(Kind::Map(Box::new(var.clone()))))));
    let field = ty(Kind::Record(vec![(
        "data".into(),
        Port::new(collection, false),
    )]));
    let concrete = callback(vec![], true);
    for generic in [
        callback(vec![Port::new(field, true)], true),
        ty(Kind::Function {
            parameters: vec![],
            returns: Box::new(Port::new(var, true)),
        }),
    ] {
        for (actual, expected) in [
            (&generic, &concrete),
            (&concrete, &generic),
            (&generic, &generic),
        ] {
            assert_eq!(
                callback_compatibility(actual, expected, &Limits::default(), u64::MAX)
                    .into_result(),
                Err(ExpressionTypeError::UnresolvedGeneric)
            );
        }
    }
}

#[test]
fn callback_parameters_widen_while_results_preserve_required_presence() {
    let required = Port::new(Ty::builtin(B::String), true);
    let optional = Port::new(Ty::builtin(B::String), false);
    let strict = callback(vec![required.clone()], true);
    let relaxed = callback(vec![optional.clone()], true);
    let absent = callback(vec![required.clone()], false);
    let subset = callback(vec![Port::new(choices(&["ok"]), true)], true);
    let two = callback(vec![required, optional], true);
    let check = |actual, expected| {
        callback_compatibility(actual, expected, &Limits::default(), u64::MAX).into_result()
    };
    assert_eq!(check(&relaxed, &strict), Ok(()));
    assert_eq!(check(&strict, &absent), Ok(()));
    assert_eq!(check(&strict, &subset), Ok(()));
    for (actual, expected) in [
        (&strict, &relaxed),
        (&absent, &strict),
        (&subset, &strict),
        (&two, &strict),
    ] {
        assert_eq!(
            check(actual, expected),
            Err(ExpressionTypeError::CallbackMismatch)
        );
    }
}
