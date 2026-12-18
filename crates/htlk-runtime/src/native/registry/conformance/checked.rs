//! Check selection and callback behavior through the same typed evaluator used by the host.
use super::*;
use crate::ExpressionTypeEnvironment;
use htlk_executable::{ExpressionContext, ExpressionKind as K, FunctionId, ScalarLiteral as L};

fn expr(kind: K) -> Expression {
    Expression::new(kind, &Limits::default()).unwrap()
}

fn int(n: i64) -> Expression {
    Expression::literal(L::Integer(n))
}

fn flag(b: bool) -> Expression {
    Expression::literal(L::Boolean(b))
}

impl Cases {
    fn id(&self, category: StandardLibrary) -> Digest {
        self.catalog
            .iter()
            .find(|(c, _)| *c == category)
            .unwrap()
            .1
            .implementation_digest()
    }

    fn call(
        &self,
        category: StandardLibrary,
        name: &str,
        arguments: Vec<Expression>,
    ) -> Expression {
        expr(K::Call {
            function: FunctionId::Library {
                library: self.id(category),
                name: name.parse().unwrap(),
            },
            arguments,
        })
    }

    fn evaluate(&self, expression: &Expression) -> V {
        let env = ExpressionTypeEnvironment {
            libraries: self.catalog.by_digest().collect(),
            ..Default::default()
        };
        let limits = Limits::default();
        let plan = CheckedExpression::new(expression, ExpressionContext::Eval, &env, None, &limits)
            .unwrap();
        self.registry
            .evaluate(&plan, &EvaluationFrame::default(), None, &budget())
            .unwrap()
            .value
    }
}

#[test]
fn callbacks_keep_source_order_and_stop_at_the_first_decisive_item() {
    use StandardLibrary::{List, Math};
    let cases = Cases::new();
    for (op, inputs, want) in [
        ("any", vec![1, 2], "true"),
        ("any", vec![3], "false"),
        ("all", vec![2, 1], "false"),
        ("all", vec![2, 4], "true"),
        ("none", vec![1, 2], "false"),
        ("none", vec![3], "true"),
        ("exactly_one", vec![1, 2, 4], "false"),
        ("exactly_one", vec![1, 2], "true"),
        ("count_where", vec![2, 1, 4], "2"),
        ("find", vec![1, 4, 2], "4"),
        ("find_index", vec![1, 4, 2], "1"),
        ("find", vec![1], "absent"),
        ("filter", vec![3, 4, 2], "[4,2]"),
        ("reject", vec![3, 4, 2], "[3]"),
        ("map", vec![1, 2], "[2,3]"),
        (
            "partition",
            vec![3, 4, 2],
            r#"{"matching":[4,2],"other":[3]}"#,
        ),
    ] {
        let name = if op == "map" {
            "increment"
        } else {
            "is_even"
        };
        let callback = expr(K::FunctionRef {
            library: cases.id(Math),
            name: name.parse().unwrap(),
        });
        let list = expr(K::List(inputs.into_iter().map(int).collect()));
        let call = cases.call(List, op, vec![list, callback]);
        let expected = if want == "absent" {
            V::Absent
        } else {
            V::Present(json(want))
        };
        assert_eq!(cases.evaluate(&call), expected, "{op}");
    }
}

#[test]
fn unused_fallback_is_not_dispatched() {
    use StandardLibrary::{List, Logic, Math, Presence};
    let cases = Cases::new();
    let invalid = cases.call(Math, "integer_divide", vec![int(1), int(0)]);
    for name in [
        "default_if_absent",
        "default_if_null",
        "default_if_empty",
        "coalesce",
    ] {
        let call = cases.call(Presence, name, vec![int(7), invalid.clone()]);
        assert_eq!(cases.evaluate(&call), V::Present(Value::Integer(7)));
    }
    let absent = cases.call(List, "get", vec![expr(K::List(vec![int(1)])), int(2)]);
    for name in ["coalesce", "default_if_absent"] {
        let call = cases.call(Presence, name, vec![absent.clone(), int(3)]);
        assert_eq!(cases.evaluate(&call), V::Present(Value::Integer(3)));
    }
    let empty = Expression::literal(L::String(String::new()));
    let fallback = Expression::literal(L::String("ok".into()));
    let call = cases.call(Presence, "default_if_empty", vec![empty, fallback]);
    assert_eq!(cases.evaluate(&call), V::Present(json("\"ok\"")));
    let bad_predicate = cases.call(Math, "is_even", vec![invalid]);
    for (premise, consequent, expected) in
        [(false, bad_predicate, true), (true, flag(false), false)]
    {
        let call = cases.call(Logic, "implies", vec![flag(premise), consequent]);
        assert_eq!(cases.evaluate(&call), V::Present(Value::Bool(expected)));
    }
}

#[test]
fn full_catalog_is_reproducible_but_a_subset_cannot_pin_the_bundle() {
    use StandardLibrary::{List, Math};
    let limits = Limits::default();
    let mut registry = NativeRegistry::new(&limits).unwrap();
    let subset = registry
        .link_standard_libraries([List, Math, List])
        .unwrap();
    assert_eq!(subset.by_digest().count(), 2);
    assert!(subset.bundle_digest().is_none());
    let full = registry.link_all_standard_libraries().unwrap();
    let catalog = StandardLibraryCatalog::discover(StandardLibrarySelection::All, &limits).unwrap();
    assert_eq!(catalog.by_digest().count(), 29);
    assert_eq!(
        full.bundle_digest().unwrap(),
        catalog.bundle_digest().unwrap()
    );
    let empty = StandardLibraryCatalog::discover(StandardLibrarySelection::None, &limits).unwrap();
    assert_eq!(empty.iter().len(), 0);
    let first = subset.iter().next().unwrap().1;
    let mut custom = NativeRegistry::new(&limits).unwrap();
    let (_, staged) =
        StandardLibraryCatalog::stage(StandardLibrarySelection::All, &limits).unwrap();
    let functions = staged
        .into_functions(first.implementation_digest())
        .unwrap();
    custom.register(first.clone(), functions).unwrap();
    assert!(matches!(
        custom.link_all_standard_libraries(),
        Err(NativeRegistryError::DuplicateLibrary)
    ));
    assert_eq!(custom.libraries.len(), 1);
}
