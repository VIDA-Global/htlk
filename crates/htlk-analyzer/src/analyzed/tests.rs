//! Compiler-facing reports must identify authored causes in the admitted document.
#[path = "../../tests/support/analysis.rs"]
mod support;

use super::{NativeSchemaOptions, analyze_document};
use crate::{DiagnosticSeverity, ScopeUse};
use htlk_executable::{cbor::Limits, *};
use support::{conditional_scope, document, ports};

#[test]
fn overlap_reports_name_each_writer_once_in_canonical_order() {
    let limits = Limits::default();
    let mut scope = conditional_scope(false);
    let guard = scope.edges[0].guard().clone();
    scope.edges.push(
        Edge::new(
            "third".parse().unwrap(),
            EdgeSource::Input("flag".parse().unwrap()),
            EdgeDestination::Output("result".parse().unwrap()),
        )
        .with_guard(guard),
    );
    scope.edges.rotate_right(1);
    let source = document(scope);
    let base = format!("/scopes/{}/edges", source.fields().root_scope);
    let analysis = analyze_document(source, NativeSchemaOptions::default(), &limits).unwrap();
    let [warning] = analysis.diagnostics() else {
        panic!("one overlapping destination")
    };
    assert_eq!(warning.code, "W_CONDITIONAL_WRITERS");
    assert_eq!(warning.severity, DiagnosticSeverity::Warning);
    let locations = std::iter::once(&warning.location).chain(&warning.related_locations);
    let pointers: Vec<_> = locations
        .map(|location| {
            assert_eq!(location.scope_use, Some(ScopeUse::Root));
            location.pointer.to_string()
        })
        .collect();
    assert_eq!(pointers, [0, 1, 2].map(|i| format!("{base}/{i}")));
    let exclusive = analyze_document(
        document(conditional_scope(true)),
        NativeSchemaOptions::default(),
        &limits,
    )
    .unwrap();
    assert!(exclusive.diagnostics().is_empty());
}

fn feedback_node() -> Node {
    let mut fields = NodeFields::new(
        "step".parse().unwrap(),
        Operation::Eval(Expression::literal(ScalarLiteral::Boolean(true))),
    );
    fields.inputs = ports("flag", BuiltinType::Boolean);
    fields.outputs = ports("value", BuiltinType::Boolean);
    Node::new(fields, &Limits::default()).unwrap()
}

#[test]
fn feedback_and_missing_writers_have_distinct_diagnostic_locations() {
    let output = EdgeSource::Output {
        node: "step".parse().unwrap(),
        port: "value".parse().unwrap(),
    };
    let mut scope = ScopeFields {
        nodes: vec![feedback_node()],
        outputs: ports("result", BuiltinType::Boolean),
        edges: vec![Edge::new(
            "publish".parse().unwrap(),
            output.clone(),
            EdgeDestination::Output("result".parse().unwrap()),
        )],
        ..Default::default()
    };
    assert_report(scope.clone(), "C_BINDING", "/nodes/0/inputs/flag");
    scope.edges.push(Edge::new(
        "feedback".parse().unwrap(),
        output,
        EdgeDestination::Input {
            node: "step".parse().unwrap(),
            port: "flag".parse().unwrap(),
        },
    ));
    assert_report(scope, "C_DEPENDENCY_CYCLE", "");
}

#[test]
fn ill_typed_guard_locates_the_invalid_child() {
    let mut scope = conditional_scope(false);
    let invalid = Expression::new(
        ExpressionKind::Not(Box::new(Expression::literal(ScalarLiteral::String(
            "secret".into(),
        )))),
        &Limits::default(),
    )
    .unwrap();
    scope.edges[0] = scope.edges[0].clone().with_guard(invalid);
    assert_report(scope, "C_TYPE", "/edges/0/guard/1");
}

fn assert_report(scope: ScopeFields, code: &str, suffix: &str) {
    let limits = Limits::default();
    let source = document(scope);
    let error = analyze_document(source.clone(), NativeSchemaOptions::default(), &limits)
        .err()
        .unwrap();
    let report = error.diagnostic(&source, &limits).unwrap();
    assert_eq!(report.code, code);
    assert_eq!(report.severity, DiagnosticSeverity::Error);
    assert_eq!(report.location.scope_use, Some(ScopeUse::Root));
    assert_eq!(
        report.location.pointer.to_string(),
        format!("/scopes/{}{suffix}", source.fields().root_scope)
    );
    report
        .location
        .pointer
        .resolve_value(&source.to_value(&limits).unwrap())
        .unwrap();
    assert!(!format!("{error} {report:?}").contains("secret"));
}
