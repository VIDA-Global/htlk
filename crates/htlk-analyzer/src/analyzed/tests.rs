//! Compiler-facing reports must identify authored causes in the admitted document.
mod context;
mod linkage;
mod locations;
mod references;
mod structure;
mod waits;

use super::{NativeSchemaOptions, analyze_document};
use crate::support::{conditional_scope, document, ports};
use crate::{DiagnosticSeverity, ScopeUse};
use htlk_executable::{cbor::Limits, *};
use std::error::Error;

#[test]
fn declaration_reuses_the_plan_but_keeps_document_and_runtime_independent() {
    let l = Limits::default();
    let original = document(conditional_scope(true));
    let mut fields = original.fields().clone();
    fields.graph_id = "other".into();
    let other = CanonicalDocument::new(fields, &l).unwrap();
    let mut session = super::AnalysisSession::new(NativeSchemaOptions::default(), &l);
    let expected = original.envelope(&l).unwrap().encode(&l).unwrap();
    let (first, envelope) = session.analyze_with_envelope(original).unwrap();
    assert_eq!(expected, envelope.encode(&l).unwrap());
    assert_eq!(first.fingerprint(), envelope.fingerprint());
    let second = session.analyze(other.clone()).unwrap();
    let separate = analyze_document(other, NativeSchemaOptions::default(), &l).unwrap();
    let plan = |d: &super::AnalyzedDocument| d.graphs().plan(&ScopeUse::Root).unwrap() as *const _;
    assert_eq!(plan(&first), plan(&second));
    assert_ne!(plan(&separate), plan(&second));
    assert_ne!(first.fingerprint(), second.fingerprint());
    assert_eq!(second.fingerprint(), separate.fingerprint());
}

#[test]
fn focused_linkage_and_independent_verification_agree_on_the_exact_root() {
    let limits = Limits::default();
    let source = document(conditional_scope(true));
    let wire = source.to_value(&limits).unwrap();
    let linked = crate::LinkedDocument::from_value(&wire, &limits).unwrap();
    let analyzed =
        analyze_document(source.clone(), NativeSchemaOptions::default(), &limits).unwrap();
    assert_eq!(linked.document(), &source);
    assert_eq!(linked.policy(), analyzed.policy());
    assert_eq!(linked.structural_summary(), analyzed.structural_summary());
    assert_eq!(
        linked.encode(&limits).unwrap(),
        source.envelope(&limits).unwrap().payload()
    );
    let graphs = crate::verify_graphs(&source, analyzed.schemas(), &limits).unwrap();
    let plan = graphs.plan(&ScopeUse::Root).unwrap();
    let [binding] = plan.bindings() else {
        panic!("one output binding")
    };
    assert_eq!(
        binding.destination(),
        &crate::WaitVertex::Output("result".parse().unwrap())
    );
    assert!(binding.required());
    assert!(binding.needs_uniqueness_check());
    assert!(!binding.may_overlap());
    assert_eq!(
        binding.candidates(),
        &["a".parse().unwrap(), "b".parse().unwrap()]
    );
}

#[test]
fn missing_nested_scope_fails_before_graph_planning_and_preserves_its_cause() {
    let limits = Limits::default();
    let valid = analyze_document(
        document(ScopeFields::default()),
        NativeSchemaOptions::default(),
        &limits,
    )
    .unwrap();
    let missing = digest::Digest::from_bytes([8; 32]);
    let node = Node::new(
        NodeFields::new("child".parse().unwrap(), Operation::Scope(missing)),
        &limits,
    )
    .unwrap();
    let source = document(ScopeFields {
        nodes: vec![node],
        ..Default::default()
    });
    let graph = crate::verify_graphs(&source, valid.schemas(), &limits)
        .err()
        .unwrap();
    assert_eq!(graph.scope_use, None);
    assert_eq!(graph.scope, None);
    let cause = graph.source().unwrap().source().unwrap();
    assert!(cause.is::<crate::LinkageError>());
    assert!(graph.to_string().contains(&graph.cause.to_string()));
    let unlocated = crate::DocumentAnalysisError::from(graph)
        .diagnostic(&source, &limits)
        .unwrap();
    assert!(unlocated.location.pointer.tokens().is_empty());
    let error = analyze_document(source.clone(), NativeSchemaOptions::default(), &limits)
        .err()
        .unwrap();
    let located = error
        .source()
        .unwrap()
        .downcast_ref::<crate::LinkageDiagnostic>()
        .unwrap();
    assert_eq!(
        located
            .source()
            .unwrap()
            .downcast_ref::<crate::LinkageError>(),
        Some(&located.error)
    );
    assert!(located.to_string().contains(&located.error.to_string()));
    let report = error.diagnostic(&source, &limits).unwrap();
    assert_eq!(report.code, "C_NAME");
    assert_eq!(report.location, located.location);
    for maximum in [1, report.location.pointer.to_string().len()] {
        let tight = Limits {
            max_document_bytes: maximum,
            ..limits
        };
        assert!(
            matches!(error.diagnostic(&source, &tight), Err(crate::LinkageError::LimitExceeded { maximum: n, .. }) if n == maximum)
        );
    }
}

fn equals(left: Expression, right: Expression) -> Expression {
    Expression::new(
        ExpressionKind::Binary {
            operator: BinaryOperator::Eq,
            left: Box::new(left),
            right: Box::new(right),
        },
        &Limits::default(),
    )
    .unwrap()
}

#[test]
fn literal_and_complement_proofs_are_symmetric_but_not_general_boolean_inference() {
    let limits = Limits::default();
    let scope = conditional_scope(true);
    let flag = scope.edges[0].guard().clone();
    let inverse = scope.edges[1].guard().clone();
    let yes = Expression::literal(ScalarLiteral::Boolean(true));
    let no = Expression::literal(ScalarLiteral::Boolean(false));
    let positive = equals(yes.clone(), flag.clone());
    let negative = equals(flag.clone(), no.clone());
    let tautology = equals(flag.clone(), flag.clone());
    let other = equals(inverse.clone(), no);
    for (left, right, overlap) in [
        (inverse.clone(), flag.clone(), false),
        (positive.clone(), negative, false),
        (positive.clone(), equals(flag, yes), true),
        (positive.clone(), other, true),
        (positive, tautology.clone(), true),
        (inverse, tautology, true),
    ] {
        let mut fields = scope.clone();
        fields.edges[0] = fields.edges[0].clone().with_guard(left);
        fields.edges[1] = fields.edges[1].clone().with_guard(right);
        let result =
            analyze_document(document(fields), NativeSchemaOptions::default(), &limits).unwrap();
        assert_eq!(result.diagnostics().len(), usize::from(overlap));
        let binding = &result.graphs().plan(&ScopeUse::Root).unwrap().bindings()[0];
        assert_eq!(binding.may_overlap(), overlap);
        assert!(binding.needs_uniqueness_check());
    }
}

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
