use super::*;

const SOURCE: &str = r#"ir_version="0.1" graph test.feedback {
    inputs={seed=string} outputs={result=string}
    nodes {
        repeat=loop {
            inputs={start=string} outputs={copy=string}
            carried={prior=inputs.start}
            body {
                nodes{}
                edges {
                    edge advance{from=carried.prior to=next.prior}
                    edge publish{from=inputs.start to=outputs.copy}
                }
            }
            until=present(outputs.copy) and length(next.prior) == length(inputs.start)
            max_iterations=2
        }
    }
    edges {
        edge seed{from=inputs.seed to=repeat.inputs.start}
        edge result{from=repeat.outputs.copy to=outputs.result}
    }
}"#;

#[test]
fn guards_resolve_sibling_outputs_but_do_not_invent_core_predicates() {
    let (compiler, _) = compiler();
    let source = SOURCE
        .replace(
            "repeat=loop {",
            "check=eval(boolean,true){when=present(repeat.outputs.copy)} repeat=loop {",
        )
        .replace(
            "graph test.feedback {",
            r#"graph test.feedback { postconditions=status(@check)=="succeeded""#,
        );
    compiler.compile_source(&source, &catalogs()).unwrap();
    for invalid in [
        source.replace("repeat.outputs.copy)", "repeat.inputs.copy)"),
        source.replace("present(", "exists("),
    ] {
        let error = compiler.compile_source(&invalid, &catalogs()).unwrap_err();
        assert_eq!(error.diagnostics[0].code, "C_NAME");
    }
}

#[test]
fn feedback_initializers_and_proposed_values_survive_canonical_readmission() {
    let (compiler, _) = compiler();
    let output = compiler.compile_source(SOURCE, &catalogs()).unwrap();
    let doc = output.canonical_document();
    let fields = doc.fields();
    let root = fields.scopes[&fields.root_scope].fields();
    let Operation::Loop {
        initializers,
        max_iterations,
        body,
        ..
    } = &root.nodes[0].fields().operation
    else {
        panic!()
    };
    assert_eq!(*max_iterations, 2);
    assert_eq!(initializers.len(), 1);
    assert_eq!(initializers[0].0.as_str(), "prior");
    assert_eq!(initializers[0].1.as_str(), "start");
    assert_ne!(*body, fields.root_scope);
    let replay = compiler.compile_document(doc.clone(), &catalogs()).unwrap();
    assert_eq!(replay.executable_bytes(), output.executable_bytes());
}

#[test]
fn feedback_blocks_reject_missing_misplaced_and_out_of_scope_members() {
    let (compiler, _) = compiler();
    for (old, new) in [
        ("inputs={seed=string}", ""),
        ("carried={prior=inputs.start}", ""),
        ("body {", "body { inputs={}"),
        ("repeat=loop {", "repeat=loop { nodes{}"),
        ("max_iterations=2", "max_iterations=0"),
        ("prior=inputs.start", "prior=inputs.other"),
        ("length(next.prior)", "length(other.prior)"),
        ("length(next.prior)", "length(next.start)"),
        ("present(outputs.copy)", "present(outputs.prior)"),
    ] {
        let source = SOURCE.replace(old, new);
        assert!(
            compiler.compile_source(&source, &catalogs()).is_err(),
            "{old} -> {new}"
        );
    }
}
