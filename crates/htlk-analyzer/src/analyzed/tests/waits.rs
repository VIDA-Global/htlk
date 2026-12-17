use super::*;
use crate::{ScopeGraphPlan, ScopeGraphRequest, ScopeVerificationErrorKind as K, WaitVertex as V};

fn reference(source: ValueReference) -> Expression {
    Expression::new(
        ExpressionKind::Ref {
            source,
            path: vec![],
        },
        &Limits::default(),
    )
    .unwrap()
}

fn verify(
    fields: ScopeFields,
    role: ScopeContext,
    until: Option<&Expression>,
) -> Result<ScopeGraphPlan, K> {
    let limits = Limits::default();
    let admitted = analyze_document(
        document(ScopeFields::default()),
        NativeSchemaOptions::default(),
        &limits,
    )
    .unwrap();
    let scope = Scope::new(fields, &limits).unwrap();
    crate::verify_scope_graph(ScopeGraphRequest {
        scope: &scope,
        role,
        until,
        libraries: &Default::default(),
        templates: &Default::default(),
        schemas: admitted.schemas(),
        limits: &limits,
    })
    .map_err(|e| e.kind)
}

fn prerequisite(plan: &ScopeGraphPlan, from: V, to: V) {
    let index = |vertex| plan.vertices().iter().position(|v| v == vertex).unwrap();
    let pair = (index(&from), index(&to));
    assert!(plan.dependencies().contains(&pair), "{from:?} -> {to:?}");
    let order = |id| {
        plan.topological_order()
            .iter()
            .position(|v| *v == id)
            .unwrap()
    };
    assert!(order(pair.0) < order(pair.1));
}

#[test]
fn loop_termination_waits_for_next_and_is_required_exactly_at_loop_uses() {
    let state = || "state".parse().unwrap();
    let until = reference(ValueReference::Next(state()));
    let body = ScopeFields {
        carried: ports("state", BuiltinType::Boolean),
        edges: vec![Edge::new(
            "retain".parse().unwrap(),
            EdgeSource::Carried(state()),
            EdgeDestination::Next(state()),
        )],
        ..Default::default()
    };
    assert_eq!(
        verify(body.clone(), ScopeContext::LoopBody, None).unwrap_err(),
        K::UseContext
    );
    assert_eq!(
        verify(ScopeFields::default(), ScopeContext::Ordinary, Some(&until)).unwrap_err(),
        K::UseContext
    );
    let plan = verify(body, ScopeContext::LoopBody, Some(&until)).unwrap();
    prerequisite(&plan, V::Next(state()), V::Until);
    prerequisite(&plan, V::Until, V::Completion);
    assert!(
        plan.environment(&crate::ExpressionSite::Until)
            .unwrap()
            .references
            .contains_key(&ValueReference::Next(state()))
    );
}

fn producer(name: &str, guard: Expression) -> Node {
    let mut fields = NodeFields::new(
        name.parse().unwrap(),
        Operation::Eval(Expression::literal(ScalarLiteral::Boolean(true))),
    );
    fields.guard = guard;
    fields.outputs = ports("value", BuiltinType::Boolean);
    Node::new(fields, &Limits::default()).unwrap()
}

#[test]
fn guard_output_reads_observe_producers_and_public_postconditions_wait_for_reduction() {
    let first = || "first".parse().unwrap();
    let second = || "second".parse().unwrap();
    let result = || "result".parse().unwrap();
    let guard = reference(ValueReference::Output {
        node: first(),
        port: "value".parse().unwrap(),
    });
    let fields = ScopeFields {
        nodes: vec![
            producer("first", Expression::literal(ScalarLiteral::Boolean(true))),
            producer("second", guard),
        ],
        outputs: ports("result", BuiltinType::Boolean),
        edges: vec![Edge::new(
            "publish".parse().unwrap(),
            EdgeSource::Output {
                node: second(),
                port: "value".parse().unwrap(),
            },
            EdgeDestination::Output(result()),
        )],
        postconditions: reference(ValueReference::ScopeOutput(result())),
        ..Default::default()
    };
    let plan = verify(fields, ScopeContext::Ordinary, None).unwrap();
    prerequisite(&plan, V::Outcome(first()), V::Admission(second()));
    prerequisite(&plan, V::Outcome(second()), V::Output(result()));
    prerequisite(&plan, V::Output(result()), V::Completion);
}
