use super::*;
use crate::{NativeSchemas, SchemaCatalog, embedded_schema_base};
use htlk_executable::JsonDocument;

fn schema() -> (NativeSchemas, Digest) {
    let limits = &Limits::default();
    let doc=JsonDocument::new(br#"{"type":"object","required":["child"],"properties":{"child":{"type":"object","required":["flag"],"properties":{"flag":{"type":"boolean"}}}}}"#,limits).unwrap();
    let id = doc.digest();
    let uri = embedded_schema_base(&doc, limits).unwrap();
    let catalog = SchemaCatalog::new(vec![(uri, doc)], limits).unwrap();
    (
        NativeSchemas::compile(&catalog, Default::default(), limits).unwrap(),
        id,
    )
}

fn expr(kind: E) -> Expression {
    Expression::new(kind, &Limits::default()).unwrap()
}

#[test]
fn schema_projection_keeps_only_the_computed_origin_and_checks_the_exact_child_path() {
    let (schemas, id) = schema();
    let limits = &Limits::default();
    let library = Digest::from_bytes([7; 32]);
    let name = || "load".parse().unwrap();
    let returns = Port::new(ty(K::Schema(id)), true);
    let sig = FunctionSignature::new(vec![], vec![], returns, limits).unwrap();
    let mut env = ExpressionTypeEnvironment::default();
    env.libraries.insert(
        library,
        Library::new(
            "data".into(),
            "1".into(),
            library,
            vec![(name(), sig)],
            limits,
        )
        .unwrap(),
    );
    let call = expr(E::Call {
        function: FunctionId::Library {
            library,
            name: name(),
        },
        arguments: vec![],
    });
    let get = |value, field: &str| {
        expr(E::Get {
            value: Box::new(value),
            path: vec![PathStep::Field(field.into())],
        })
    };
    let child = get(call, "child");
    let record = expr(E::Record(vec![("copy".into(), child)]));
    let expression = get(get(record, "copy"), "flag");
    let ctx = ExpressionContext::Eval;
    let analysis =
        check_expression_with_schemas(&expression, ctx, &env, None, &schemas, limits).unwrap();
    let diagnostic =
        check_expression_diagnostic(&expression, ctx, &env, None, Some(&schemas), limits).unwrap();
    assert_eq!(analysis, diagnostic);
    assert_eq!(analysis.result().value_type(), &T::builtin(P::Boolean));
    assert!(analysis.retains_schema_root(&[0, 0, 0]));
    assert!(!analysis.retains_schema_root(&[0]));
    assert!(!analysis.retains_schema_root(&[]));
    assert!(analysis.checks_at(&[]).iter().any(|check| {
        matches!(&check.kind, RuntimeTypeCheckKind::Projection {
            step: PathStep::Field(field), ..
        } if field == "flag")
    }));
    assert!(analysis.checks_at(&[0, 0]).iter().any(
        |c| matches!(c.kind, RuntimeTypeCheckKind::SchemaProjection { schema, .. } if schema == id)
    ));
    for path in [&[][..], &[0], &[0, 0], &[1]] {
        let expected: Vec<_> = analysis
            .runtime_checks()
            .iter()
            .filter(|check| check.expression_path == path)
            .cloned()
            .collect();
        assert_eq!(analysis.checks_at(path), expected);
    }
}

#[test]
fn schema_derived_members_do_not_open_their_enclosing_record_to_unknown_fields() {
    let (schemas, id) = schema();
    let mut env = ExpressionTypeEnvironment::default();
    let source = ValueReference::Input("data".parse().unwrap());
    env.references
        .insert(source.clone(), Port::new(ty(K::Schema(id)), true));
    let child = expr(E::Ref {
        source,
        path: vec![PathStep::Field("child".into())],
    });
    let record = expr(E::Record(vec![("copy".into(), child)]));
    let list = expr(E::List(vec![record]));
    let select = |name: &str| {
        let get = expr(E::Get {
            value: Box::new(list.clone()),
            path: vec![
                PathStep::Index(0),
                PathStep::Field(name.into()),
                PathStep::Field("flag".into()),
            ],
        });
        check_expression_with_schemas(
            &get,
            ExpressionContext::Eval,
            &env,
            None,
            &schemas,
            &Limits::default(),
        )
    };
    assert_eq!(
        select("copy").unwrap().result().value_type(),
        &T::builtin(P::Boolean)
    );
    assert_eq!(
        select("missing"),
        Err(ExpressionTypeError::InvalidProjection)
    );
}

#[test]
fn diagnostics_retain_the_first_invalid_child_and_its_typed_source() {
    use std::error::Error;
    let unknown = expr(E::Ref {
        source: ValueReference::Input("missing".parse().unwrap()),
        path: vec![],
    });
    let expression = expr(E::Binary {
        operator: B::And,
        left: Box::new(Expression::literal(L::Boolean(false))),
        right: Box::new(expr(E::Not(Box::new(unknown)))),
    });
    let diagnostic = check_expression_diagnostic(
        &expression,
        ExpressionContext::Eval,
        &Default::default(),
        None,
        None,
        &Limits::default(),
    )
    .unwrap_err();
    assert_eq!(diagnostic.expression_path, [1, 0]);
    let cause = diagnostic
        .source()
        .unwrap()
        .downcast_ref::<ExpressionTypeError>()
        .unwrap();
    assert_eq!(*cause, ExpressionTypeError::UnknownReference);
    assert_eq!(
        diagnostic.to_string(),
        format!("expression at [1, 0]: {cause}")
    );
}
