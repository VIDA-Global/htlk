//! Bundle pins select a source namespace, not a new executable dependency.
#[allow(dead_code)]
mod support;
use htlk::{compiler::Compiler, runtime::StandardLibrary};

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
