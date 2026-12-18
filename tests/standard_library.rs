//! Bundle pins select a source namespace, not a new executable dependency.
#[allow(dead_code)]
#[path = "support/e2e.rs"]
mod e2e;
#[allow(dead_code)]
mod support;
use htlk::{compiler::Compiler, runtime::StandardLibrary};
use htlk_executable::{ExpressionContext, Operation, cbor::Value};
use htlk_runtime::{CheckedExpression, EvaluationFrame, EvaluationValue};

fn evaluate(ty: &str, expression: &str) -> Value {
    let (base, mut registry) = support::native_compiler();
    let mut config = base.config().clone();
    config
        .libraries
        .extend(registry.link_all_standard_libraries().unwrap().by_digest());
    let compiler = Compiler::new(config).unwrap();
    let pin = compiler.standard_bundle_digest().unwrap();
    let source = format!(
        r#"ir_version="0.1"
      function_library std=functions.standard(){{version="1" digest="{pin}"}}
      prompt greeting="Hello {{name}} {{name}}"
      graph example.test{{inputs={{}} outputs={{result={ty}}}
      nodes{{test=eval({ty},{expression})}}
      edges{{edge out{{from=test.outputs.value to=outputs.result}}}}}}"#
    );
    let compiled = compiler
        .compile_source(&source, &support::catalogs())
        .unwrap();
    let fields = compiled.canonical_document.fields();
    let node = fields.scopes.values().next().unwrap().fields().nodes[0].fields();
    let Operation::Eval(expr) = &node.operation else {
        panic!()
    };
    let mut env = htlk_analyzer::ExpressionTypeEnvironment::default();
    env.libraries.clone_from(&fields.libraries);
    let config = compiler.config();
    let checked = CheckedExpression::new(
        expr,
        ExpressionContext::Eval,
        &env,
        node.outputs.get("value"),
        &config.limits,
    )
    .unwrap();
    let mut budget = config.policy.fields().evaluator_limits.clone();
    // Both literal admission and regex matching reserve the compiler allowance.
    budget.max_steps = 1_000_000;
    let result = registry
        .evaluate(&checked, &EvaluationFrame::default(), None, &budget)
        .unwrap();
    let EvaluationValue::Present(value) = result.value else {
        panic!()
    };
    value
}

#[test]
fn unused_fallback_does_not_evaluate_and_template_slots_are_distinct() {
    assert_eq!(
        evaluate(
            "integer",
            "std.presence.default_if_absent(7,std.math.integer_divide(1,0))"
        ),
        Value::Integer(7)
    );
    assert_eq!(
        evaluate(
            "integer",
            "std.presence.default_if_absent(std.list.get([1],2),9)"
        ),
        Value::Integer(9)
    );
    assert_eq!(
        evaluate("integer", "std.template.placeholder_count(&greeting)"),
        Value::Integer(1)
    );
}

#[test]
fn precedence_ignores_build_and_median_interpolates() {
    assert_eq!(
        evaluate(
            "boolean",
            r#"std.version.equals("1.0.0+1","1.0.0+2") and std.stats.median([4,1,3,2]) == 2.5"#
        ),
        Value::Bool(true)
    );
}

#[test]
fn digest_of_decoded_bytes_matches_known_vector() {
    assert_eq!(
        evaluate(
            "string",
            r#"std.digest.sha256(std.encoding.base64_decode("YWJj"))"#
        ),
        Value::Text(
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()
        )
    );
}

#[test]
fn lexical_boundaries_are_component_based() {
    assert_eq!(
        evaluate(
            "boolean",
            r#"not std.path.is_within("/rooted","/root") and std.net.in_cidr("::1","::/0") and std.uri.same_origin("https://EXAMPLE.org","https://example.org:443/a")"#
        ),
        Value::Bool(true)
    );
}

#[test]
fn timestamps_normalize_offsets_before_arithmetic() {
    assert_eq!(
        evaluate(
            "string",
            r#"std.time.add_ms("2024-03-01T00:00:00+02:00",std.duration.parse_ms("1h"))"#
        ),
        Value::Text("2024-02-29T23:00:00Z".into())
    );
}

#[test]
fn terminal_predicates_do_not_count_skips_as_failures() {
    assert_eq!(
        evaluate(
            "boolean",
            r#"std.execution.none_failed(["succeeded","skipped"]) and not std.errors.exists(null)"#
        ),
        Value::Bool(true)
    );
}

#[test]
fn json_diff_applies_to_original() {
    assert_eq!(
        evaluate(
            "boolean",
            r#"std.json.equals(std.json.apply_patch([1],std.json.diff([1],[2,3])),[2,3])"#
        ),
        Value::Bool(true)
    );
}

#[test]
fn set_union_retains_first_encounters() {
    assert_eq!(
        evaluate("list(integer)", "std.set.union([3,3,1],[1,2])"),
        Value::Array(vec![
            Value::Integer(3),
            Value::Integer(1),
            Value::Integer(2)
        ])
    );
}

#[test]
fn scalar_indices_and_full_match_alternatives() {
    assert_eq!(
        evaluate("string", r#"std.text.substring("a🥭z",1,2)"#),
        Value::Text("🥭".into())
    );
    assert_eq!(
        evaluate("boolean", r#"std.regex.matches("ab",/a|ab/)"#),
        Value::Bool(true)
    );
}

#[test]
fn integer_round_trip_and_filter() {
    assert_eq!(
        evaluate(
            "integer",
            "std.convert.parse_integer(std.convert.format_integer(-255,16),16)"
        ),
        Value::Integer(-255)
    );
    assert_eq!(
        evaluate(
            "list(integer)",
            "std.list.filter([1,4,2,3],&std.math.is_even)"
        ),
        Value::Array(vec![Value::Integer(4), Value::Integer(2)])
    );
}

#[test]
fn nested_callbacks_and_null_tests() {
    assert_eq!(
        evaluate(
            "list(integer)",
            "std.list.filter([3,1,2],&std.types.is_integer)"
        ),
        Value::Array(vec![
            Value::Integer(3),
            Value::Integer(1),
            Value::Integer(2)
        ])
    );
    assert_eq!(
        evaluate(
            "boolean",
            "std.logic.majority([std.presence.is_null(null),std.compare.deep_equal([2],[2]),false])"
        ),
        Value::Bool(true)
    );
}

#[test]
fn append_preserves_prefix_and_distinct_keeps_encounter_order() {
    assert_eq!(
        evaluate("list(integer)", "std.list.append([3,1],2)"),
        Value::Array(vec![
            Value::Integer(3),
            Value::Integer(1),
            Value::Integer(2)
        ])
    );
    assert_eq!(
        evaluate("list(integer)", "std.list.distinct([3,1,3])"),
        Value::Array(vec![Value::Integer(3), Value::Integer(1)])
    );
}

#[test]
fn loop_carries_the_new_list_and_terminates_on_its_length() {
    use htlk_runtime::{
        Runtime,
        execution::{ExecutionConfig, ExecutionEngine},
        records::{InputValue, RunStatus},
    };
    use std::{collections::BTreeMap, sync::Arc};
    let (base, mut registry) = support::native_compiler_with_timeouts(30000, 10000);
    let mut config = base.config().clone();
    let list = registry
        .link_standard_library(StandardLibrary::List)
        .unwrap();
    let pin = list.implementation_digest();
    config.libraries.insert(pin, list);
    let source = format!(
        r#"ir_version="0.1"
        function_library list=functions.library("htlk.list"){{version="1" digest="{pin}"}}
        graph example.accumulate {{
          inputs={{seed=list(integer)}} outputs={{items=list(integer)}}
          nodes {{
            grow=loop {{
              inputs={{seed=list(integer)}} outputs={{items=list(integer)}}
              carried={{items=inputs.seed}}
              body {{
                nodes {{
                  step=eval(list(integer),list.append(inputs.items,length(inputs.items))) {{
                    inputs={{items=list(integer)}}
                  }}
                }}
                edges {{
                  edge prior {{from=carried.items to=step.inputs.items}}
                  edge again {{from=step.outputs.value to=next.items}}
                  edge result {{from=step.outputs.value to=outputs.items}}
                }}
              }}
              until=length(next.items)>=3
              max_iterations=3
            }}
          }}
          edges {{
            edge seed {{from=inputs.seed to=grow.inputs.seed}}
            edge items {{from=grow.outputs.items to=outputs.items}}
          }}
        }}"#
    );
    let compiled = Compiler::new(config)
        .unwrap()
        .compile_source(&source, &support::catalogs())
        .unwrap();
    htlk_runtime::verify_executable(
        compiled.executable_bytes(),
        &registry,
        &base.config().limits,
    )
    .unwrap();
    actix::System::new().block_on(async {
        let store = support::store::TestStore::in_memory(Default::default())
            .await
            .unwrap();
        let runtime = Arc::new(
            Runtime::new(
                store.clone(),
                Arc::new(registry),
                Arc::new(e2e::Policy),
                Default::default(),
            )
            .unwrap(),
        );
        let owner = e2e::caller();
        runtime
            .register_graph(&owner, compiled.executable_bytes(), &[])
            .await
            .unwrap();
        let engine = ExecutionEngine::launch(runtime.clone(), ExecutionConfig::default()).unwrap();
        let inputs = BTreeMap::from([(
            "seed".parse().unwrap(),
            InputValue::Inline(Value::Array(vec![])),
        )]);
        let run = runtime
            .start_run(&owner, compiled.fingerprint, &inputs, "accumulate", None)
            .await
            .unwrap();
        let view = e2e::terminal(&runtime, &run.run_id).await;
        assert_eq!(view.header.status, RunStatus::Succeeded, "{view:#?}");
        assert_eq!(
            e2e::output(&runtime, &view, "items").await,
            Value::Array((0..3).map(Value::Integer).collect())
        );
        engine.shutdown().await.unwrap();
        e2e::assert_replay(&store, &run.run_id).await;
        let retried = runtime
            .start_run(&owner, compiled.fingerprint, &inputs, "accumulate", None)
            .await
            .unwrap();
        assert_eq!(run.run_id, retried.run_id);
        store.close().await.unwrap();
    });
}

#[test]
fn standard_bundle_lowers_to_only_the_reached_manifest() {
    let (base, mut registry) = support::native_compiler_with_timeouts(10000, 1000);
    let mut config = base.config().clone();
    let all = registry.link_all_standard_libraries().unwrap();
    config.libraries.extend(all.by_digest());
    let compiler = Compiler::new(config).unwrap();
    let pin = compiler.standard_bundle_digest().unwrap();
    let content = all
        .iter()
        .find(|(k, _)| *k == StandardLibrary::McpContent)
        .unwrap()
        .1;
    assert_eq!(all.bundle_digest(), Some(pin));
    assert_eq!(all.iter().len(), 29);
    let digest = content.implementation_digest();
    let source = format!(
        r#"ir_version="0.1"
      function_library std=functions.standard(){{version="1" digest="{pin}"}}
      graph example.bundle{{inputs={{}} outputs={{ok=boolean}}
      nodes{{test=eval(boolean,std.content.text_contains("hello","ell"))}}
      edges{{edge ok{{from=test.outputs.value to=outputs.ok}}}}}}"#
    );
    let direct = source
        .replace(
            "functions.standard()",
            "functions.library(\"htlk.mcp-content\")",
        )
        .replace(&pin.to_string(), &digest.to_string())
        .replace("version=\"1\"", "version=\"2\"")
        .replace("std.content.", "std.");
    let compiled = compiler
        .compile_source(&source, &support::catalogs())
        .unwrap();
    let explicit = compiler
        .compile_source(&direct, &support::catalogs())
        .unwrap();
    assert_eq!(compiled.executable_bytes(), explicit.executable_bytes());
    assert_eq!(compiled.canonical_document.fields().libraries.len(), 1);
    let unused = source.replace("std.content.text_contains(\"hello\",\"ell\")", "true");
    assert!(
        compiler
            .compile_source(&unused, &support::catalogs())
            .unwrap()
            .canonical_document
            .fields()
            .libraries
            .is_empty()
    );
    for invalid in [
        unused.replace(&pin.to_string(), &digest.to_string()),
        source.replace(".content.", ".unknown."),
    ] {
        assert!(
            compiler
                .compile_source(&invalid, &support::catalogs())
                .is_err()
        );
    }
}
