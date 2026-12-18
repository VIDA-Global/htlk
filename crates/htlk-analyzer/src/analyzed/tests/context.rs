use super::*;

#[test]
fn nested_signature_variables_require_their_own_declaration_on_either_side() {
    use ValueTypeKind as K;
    let limits = Limits::default();
    let ty = |kind| ValueType::new(kind, TypeContext::Signature, &limits).unwrap();
    let variable = ty(K::Var("t".parse().unwrap()));
    let plain = Port::new(ValueType::builtin(BuiltinType::String), true);
    let nested = ty(K::List(Box::new(ty(K::Map(Box::new(variable))))));
    let record = ty(K::Record(vec![("key".into(), Port::new(nested, false))]));
    let union = Port::new(
        ty(K::Union(vec![
            record,
            ValueType::builtin(BuiltinType::Null),
        ])),
        true,
    );
    for (argument, result) in [(union.clone(), plain.clone()), (plain.clone(), union)] {
        let callback = ty(K::Function {
            parameters: vec![argument],
            returns: Box::new(result),
        });
        let callback = Port::new(callback, true);
        for (args, ret) in [(vec![callback.clone()], plain.clone()), (vec![], callback)] {
            for name in ["t", "other"] {
                let signature = FunctionSignature::new(
                    vec![name.parse().unwrap()],
                    args.clone(),
                    ret.clone(),
                    &limits,
                )
                .unwrap();
                let expected = if name == "t" {
                    Ok(())
                } else {
                    Err(MetadataError::UndeclaredTypeVariable)
                };
                assert_eq!(
                    crate::check_function_signature(&signature, &limits),
                    expected
                );
            }
        }
    }
}

use crate::{
    DocumentAnalysisError, GraphVerificationError, ScopeVerificationError,
    ScopeVerificationErrorKind,
};

#[test]
fn unobserved_evaluation_names_the_node_and_derived_limits_name_the_scope() {
    let limits = Limits::default();
    let mut fields = NodeFields::new(
        "unused".parse().unwrap(),
        Operation::Eval(Expression::literal(ScalarLiteral::Boolean(true))),
    );
    fields.outputs = ports("value", BuiltinType::Boolean);
    assert_report(
        ScopeFields {
            nodes: vec![Node::new(fields, &limits).unwrap()],
            ..Default::default()
        },
        "C_UNUSED_NODE",
        "/nodes/0",
    );
    let source = document(conditional_scope(true));
    let root = source.fields().root_scope;
    let error = DocumentAnalysisError::from(GraphVerificationError {
        scope_use: Some(ScopeUse::Root),
        scope: Some(root),
        cause: Box::new(ScopeVerificationError {
            site: None,
            expression_path: None,
            kind: ScopeVerificationErrorKind::Limit,
        }),
    });
    let report = error.diagnostic(&source, &limits).unwrap();
    assert_eq!(report.code, "C_POLICY");
    assert_eq!(
        report.location.pointer.to_string(),
        format!("/scopes/{root}")
    );
    assert!(report.related_locations.is_empty());
}

fn check(fields: ScopeFields, role: ScopeContext, expected: GraphRecordError, suffix: &str) {
    let scope = Scope::new(fields, &Limits::default()).unwrap();
    let mut path = None;
    let base = "/scopes/definition";
    assert_eq!(
        crate::context::scope_at(&scope, role, base, &mut path),
        Err(expected)
    );
    assert_eq!(path.unwrap(), format!("{base}{suffix}"));
}

#[test]
fn carried_values_and_next_writers_are_local_to_the_loop_body() {
    use GraphRecordError::{InvalidScopeRole, UnknownEndpoint};
    use ScopeContext::{LoopBody, Ordinary};
    let name = || "state".parse().unwrap();
    let edge = |source, dest| ScopeFields {
        inputs: ports("state", BuiltinType::Boolean),
        outputs: ports("state", BuiltinType::Boolean),
        edges: vec![Edge::new("wire".parse().unwrap(), source, dest)],
        ..Default::default()
    };
    let read = edge(EdgeSource::Carried(name()), EdgeDestination::Output(name()));
    let write = edge(EdgeSource::Input(name()), EdgeDestination::Next(name()));
    for (scope, site, end) in [
        (read, "carried source", "source"),
        (write, "next destination", "destination"),
    ] {
        let path = format!("/edges/0/{end}");
        check(scope.clone(), Ordinary, InvalidScopeRole, &path);
        check(scope.clone(), LoopBody, UnknownEndpoint(site), &path);
        let declared = ScopeFields {
            carried: ports("state", BuiltinType::Boolean),
            ..scope
        };
        check(declared.clone(), Ordinary, InvalidScopeRole, "");
        let valid = Scope::new(declared, &Limits::default()).unwrap();
        crate::context::scope(&valid, LoopBody).unwrap();
    }
}

#[test]
fn initializer_inputs_belong_to_the_wrapper_not_the_enclosing_scope() {
    let wrapper = NodeFields::new(
        "repeat".parse().unwrap(),
        Operation::Loop {
            body: digest::Digest::from_bytes([1; 32]),
            initializers: vec![("state".parse().unwrap(), "seed".parse().unwrap())],
            until: Expression::literal(ScalarLiteral::Boolean(true)),
            max_iterations: 2,
        },
    );
    let fields = ScopeFields {
        inputs: ports("seed", BuiltinType::Boolean),
        nodes: vec![Node::new(wrapper, &Limits::default()).unwrap()],
        ..Default::default()
    };
    check(
        fields,
        ScopeContext::Ordinary,
        GraphRecordError::UnknownEndpoint("loop initializer input"),
        "/nodes/0/operation",
    );
}
