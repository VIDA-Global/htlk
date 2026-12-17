use super::*;
use RuntimeTypeCheckKind::{Comparison, Length};

fn input(env: &mut ExpressionTypeEnvironment, name: &str, value: T) -> Expression {
    let source = ValueReference::Input(name.parse().unwrap());
    env.references
        .insert(source.clone(), Port::new(value, true));
    Expression::new(
        E::Ref {
            source,
            path: vec![],
        },
        &Limits::default(),
    )
    .unwrap()
}

fn compare(operator: B, a: T, b: T) -> Result<Vec<RuntimeTypeCheckKind>, ExpressionTypeError> {
    let mut env = ExpressionTypeEnvironment::default();
    let limits = &Limits::default();
    let expression = Expression::new(
        E::Binary {
            operator,
            left: Box::new(input(&mut env, "a", a)),
            right: Box::new(input(&mut env, "b", b)),
        },
        limits,
    )
    .unwrap();
    let plan = check_condition(&expression, ExpressionContext::Eval, &env, limits)?;
    Ok(plan
        .checks_at(&[])
        .iter()
        .map(|check| check.kind.clone())
        .collect())
}

#[test]
fn numeric_schema_comparisons_keep_both_native_number_representations() {
    use crate::{NativeSchemas, SchemaCatalog, embedded_schema_base};
    let limits = &Limits::default();
    let doc = htlk_executable::JsonDocument::new(br#"{"type":"number"}"#, limits).unwrap();
    let number = ty(K::Schema(doc.digest()));
    let uri = embedded_schema_base(&doc, limits).unwrap();
    let catalog = SchemaCatalog::new(vec![(uri, doc)], limits).unwrap();
    let schemas = NativeSchemas::compile(&catalog, Default::default(), limits).unwrap();
    for other in [P::Integer, P::Float, P::String] {
        let mut env = ExpressionTypeEnvironment::default();
        let comparison = Expression::new(
            E::Binary {
                operator: B::Lt,
                left: Box::new(input(&mut env, "amount", number.clone())),
                right: Box::new(input(&mut env, "threshold", T::builtin(other))),
            },
            limits,
        )
        .unwrap();
        let plan = check_expression_with_schemas(
            &comparison,
            ExpressionContext::Eval,
            &env,
            None,
            &schemas,
            limits,
        );
        if other == P::String {
            assert_eq!(plan.unwrap_err(), ExpressionTypeError::OperandType);
        } else {
            assert!(
                plan.unwrap()
                    .checks_at(&[])
                    .iter()
                    .any(|check| check.kind == Comparison(B::Lt))
            );
        }
    }
}

#[test]
fn disjoint_enums_in_a_union_still_share_the_text_representation() {
    let choices = ["north", "south"].map(|label| ty(K::Enum(vec![label.into()])));
    let direction = ty(K::Union(choices.to_vec()));
    for op in [B::Eq, B::Lt] {
        assert_eq!(
            compare(op, direction.clone(), T::builtin(P::String)),
            Ok(vec![])
        );
        assert_eq!(
            compare(op, direction.clone(), T::builtin(P::Json)),
            Ok(vec![Comparison(op)])
        );
    }
}

#[test]
fn scalar_operators_never_coerce_disjoint_representations() {
    let types = [
        P::Integer,
        P::Float,
        P::String,
        P::Null,
        P::Boolean,
        P::Bytes,
        P::Regex,
    ];
    for op in [B::Eq, B::Ne, B::Lt, B::Le, B::Gt, B::Ge] {
        let permitted: &[P] = match op {
            B::Eq | B::Ne => &[P::Integer, P::Float, P::String, P::Null, P::Boolean],
            _ => &[P::Integer, P::Float, P::String],
        };
        for a in types {
            for b in types {
                let expected = if permitted.contains(&a) && a == b {
                    Ok(vec![])
                } else {
                    Err(ExpressionTypeError::OperandType)
                };
                assert_eq!(
                    compare(op, T::builtin(a), T::builtin(b)),
                    expected,
                    "{a:?} {op:?} {b:?}"
                );
            }
        }
    }
}

#[test]
fn a_null_test_needs_no_content_check_but_two_nullable_inputs_do() {
    let null = T::builtin(P::Null);
    let nullable = ty(K::Union(vec![null.clone(), T::builtin(P::String)]));
    for value in [nullable, T::builtin(P::Json)] {
        for op in [B::Eq, B::Ne] {
            assert_eq!(compare(op, value.clone(), null.clone()), Ok(vec![]));
            assert_eq!(compare(op, null.clone(), value.clone()), Ok(vec![]));
            assert_eq!(
                compare(op, value.clone(), value.clone()),
                Ok(vec![Comparison(op)])
            );
        }
        assert_eq!(
            compare(B::Lt, value.clone(), null.clone()),
            Err(ExpressionTypeError::OperandType)
        );
        assert_eq!(
            compare(B::Ge, value, T::builtin(P::String)),
            Ok(vec![Comparison(B::Ge)])
        );
    }
}

#[test]
fn length_requires_a_check_only_when_some_variants_are_unsized() {
    let limits = &Limits::default();
    let union = |variants: [P; 3]| ty(K::Union(variants.into_iter().map(T::builtin).collect()));
    for (value, expected) in [
        (T::builtin(P::Json), Ok(vec![Length])),
        (union([P::String, P::Bytes, P::Regex]), Ok(vec![])),
        (
            union([P::Boolean, P::Integer, P::Float]),
            Err(ExpressionTypeError::OperandType),
        ),
        (union([P::Integer, P::String, P::Null]), Ok(vec![Length])),
    ] {
        let mut env = ExpressionTypeEnvironment::default();
        let call = Expression::new(
            E::Call {
                function: FunctionId::Core(C::Length),
                arguments: vec![input(&mut env, "value", value)],
            },
            limits,
        )
        .unwrap();
        let result =
            check_expression(&call, ExpressionContext::Eval, &env, None, limits).map(|plan| {
                plan.runtime_checks()
                    .iter()
                    .map(|c| c.kind.clone())
                    .collect::<Vec<_>>()
            });
        assert_eq!(result, expected);
    }
}
