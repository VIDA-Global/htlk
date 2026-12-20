use super::*;

#[test]
fn decoded_artifact_type_is_part_of_executable_identity() {
    let (compiler, _) = compiler();
    let source = r#"ir_version="0.1"
        graph inspect.decode {
            inputs={pin=record {run_id=string,position=record {namespace=string,number=integer}},reference=bytes}
            outputs={result=record {availability=string}}
            nodes{read=inspect.read_content(TYPE) bound=eval(integer,128)}
            edges{
                edge pinned{from=inputs.pin to=read.inputs.snapshot}
                edge reference{from=inputs.reference to=read.inputs.reference}
                edge size{from=bound.outputs.value to=read.inputs.max_bytes}
                edge result{from=read.outputs.value to=outputs.result}
            }
        }"#;
    let compile =
        |ty: &str| compiler.compile_source(&source.replace("TYPE", ty), &MCPCatalogInputs::empty());
    let integer = compile("integer").unwrap();
    let bytes = compile("bytes").unwrap();
    assert_ne!(integer.fingerprint, bytes.fingerprint);
    // The untyped form cannot silently infer a content kind from the reference.
    assert!(compile("").is_err());
}

#[test]
fn bad_inspection_names_locate_the_method_not_the_parenthesis() {
    let (compiler, _) = compiler();
    for name in ["not_a_query", "open_caller", "read_artifact"] {
        let source = MAIN.replace("nodes{}", &format!("nodes{{pin=inspect.{name}()}}"));
        let error = compiler
            .compile_source(&source, &MCPCatalogInputs::empty())
            .unwrap_err();
        let DiagnosticLocation::SourceSpan(span) = &error.diagnostics[0].location else {
            panic!()
        };
        assert_eq!(&source[span.start_byte..span.end_byte], name);
    }
}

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
