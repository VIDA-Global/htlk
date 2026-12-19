use super::*;

#[test]
fn caller_is_static_and_cannot_be_combined_with_explicit_identity() {
    let (compiler, _) = compiler();
    let source = r#"ir_version="0.1"
        graph inspect.me {
            inputs={} outputs={pin=record {run_id=string}}
            nodes{read_pin=inspect.open_snapshot(caller)}
            edges{edge result{from=read_pin.outputs.value to=outputs.pin}}
        }"#;
    let compile = |operation: &str| {
        compiler.compile_source(
            &source.replace("inspect.open_snapshot(caller)", operation),
            &catalogs(),
        )
    };
    compile("inspect.open_snapshot(caller)").unwrap();
    for operation in [
        "inspect.open_snapshot()",
        "inspect.open_caller()",
        "inspect.open_snapshot(principal)",
        "inspect.open_snapshot(caller,caller)",
        "inspect.read_history(caller)",
        "inspect.unknown()",
        "inspect.open_snapshot(caller){inputs={tenant=string}}",
        "inspect.open_snapshot(caller){timeout_ms=1}",
        "inspect.open_snapshot(caller){retry{max_attempts=2 on=[] backoff_ms=[0]}}",
        "inspect.open_snapshot(caller){limits={page_size=0}}",
    ] {
        assert!(compile(operation).is_err(), "{operation}");
    }
}
