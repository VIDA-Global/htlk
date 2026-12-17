use super::*;

const CHAIN: &str = r#"{
    "id":"test.pipeline","left_alias":"start","right_alias":"finish",
    "inputs":[{"name":"data","to":[{"graph":"left","port":"a"}]}],
    "edges":[{"id":"link","from":{"graph":"left","port":"b"},"to":{"graph":"right","port":"x"}}],
    "outputs":[{"name":"result","from":{"graph":"right","port":"y"}}]
}"#;

fn operand(compiler: &Compiler, input: &str, output: &str) -> CanonicalDocument {
    let source = format!(
        r#"ir_version="0.1" graph test.{input} {{
        inputs={{{input}=string}} outputs={{{output}=string}} nodes{{}}
        edges{{edge copy{{from=inputs.{input} to=outputs.{output}}}}}
    }}"#
    );
    compiler
        .compile_source(&source, &catalogs())
        .unwrap()
        .into_artifact()
        .canonical_document
}

#[test]
fn asymmetric_operands_compose_only_through_their_public_interfaces() {
    let (compiler, _) = compiler();
    let left = operand(&compiler, "a", "b");
    let right = operand(&compiler, "x", "y");
    let spec = JoinSpec::from_json(CHAIN.as_bytes(), &Limits::default()).unwrap();
    let joined = compiler
        .join_graphs(&left, &right, &spec, &catalogs())
        .unwrap();
    let fields = joined.canonical_document.fields();
    let root = fields.scopes[&fields.root_scope].fields();
    assert_eq!(root.nodes.len(), 2);
    for (alias, original) in [("start", &left), ("finish", &right)] {
        let node = root
            .nodes
            .iter()
            .find(|n| n.id().as_str() == alias)
            .unwrap();
        assert_eq!(
            node.fields().operation,
            Operation::Scope(original.fields().root_scope)
        );
    }
    let id = |name: &str| name.parse::<Identifier>().unwrap();
    let input = |node, port| EdgeDestination::Input {
        node: id(node),
        port: id(port),
    };
    let output = |node, port| EdgeSource::Output {
        node: id(node),
        port: id(port),
    };
    assert_eq!(root.edges.len(), 3);
    for (source, destination) in [
        (EdgeSource::Input(id("data")), input("start", "a")),
        (output("start", "b"), input("finish", "x")),
        (output("finish", "y"), EdgeDestination::Output(id("result"))),
    ] {
        assert!(
            root.edges
                .iter()
                .any(|edge| edge.source() == &source && edge.destination() == &destination)
        );
    }
}

#[test]
fn invalid_routes_and_generated_edge_collisions_fail_before_graph_admission() {
    let (compiler, _) = compiler();
    let left = operand(&compiler, "a", "b");
    let right = operand(&compiler, "x", "y");
    for invalid in [
        CHAIN.replace("finish", "start"),
        CHAIN.replace("link", "join_in_0"),
        CHAIN.replace("link", "join_out_0"),
        CHAIN.replace("\"x\"", "\"y\""),
        CHAIN.replace("\"b\"", "\"a\""),
        CHAIN.replace("\"right\"", "\"left\""),
        CHAIN.replace(
            r#""graph":"left","port":"a""#,
            r#""graph":"right","port":"x""#,
        ),
    ] {
        let spec = JoinSpec::from_json(invalid.as_bytes(), &Limits::default()).unwrap();
        let failure = compiler
            .join_graphs(&left, &right, &spec, &catalogs())
            .unwrap_err();
        assert_eq!(failure.diagnostics[0].code, "C_JOIN", "{invalid}");
    }
}

#[test]
fn operand_byte_limit_counts_both_encodings_before_inspecting_the_route() {
    let (mut compiler, _) = compiler();
    let left = operand(&compiler, "a", "b");
    let right = operand(&compiler, "long_name", "y");
    let limits = Limits::default();
    let total = left.encode(&limits).unwrap().len() + right.encode(&limits).unwrap().len();
    let spec = JoinSpec::from_json(CHAIN.as_bytes(), &limits).unwrap();
    for (limit, code) in [(total, "C_JOIN"), (total - 1, "C_SOURCE_LIMIT")] {
        compiler.config.frontend.max_intermediate_bytes = limit;
        let failure = compiler
            .join_graphs(&left, &right, &spec, &catalogs())
            .unwrap_err();
        assert_eq!(failure.diagnostics[0].code, code);
    }
}
