use crate::{
    analyzer::NativeSchemaOptions,
    executable::{cbor::Limits, digest::Digest, *},
    *,
};
use std::collections::BTreeMap;
#[path = "../tests/support/mod.rs"]
mod support;
use support::{bundle_with_sources, catalogs, compiler};
mod admission;
mod composition;
mod inspection;
mod lowering;
mod observations;

const MAIN: &str = r#"ir_version="0.1" graph test.empty{inputs={} outputs={} nodes{} edges{}}"#;

#[test]
fn imports_are_traversed_even_when_no_export_is_used() {
    let (compiler, _) = compiler();
    let import = r#"import lib from "self/lib""#;
    let main = MAIN.replace("graph", &format!("{import} graph"));
    let compile = |entry: &str, library: &str| {
        let bundle = bundle_with_sources(&[("main", entry), ("lib", library)]);
        compiler.compile_bundle(&bundle, &catalogs())
    };
    let empty = r#"ir_version="0.1""#;
    compile(&main, empty).unwrap();
    for (entry, lib, code) in [
        (
            main.clone(),
            r#"ir_version="0.1" import back from "self/main""#,
            "C_IMPORT_CYCLE",
        ),
        (
            main.replace("graph", &format!("{import} graph")),
            empty,
            "C_DUPLICATE",
        ),
        (main.replace("self/lib", "unknown/lib"), empty, "C_IMPORT"),
        (main.replace("self/lib", "self/../lib"), empty, "C_IMPORT"),
    ] {
        assert_eq!(compile(&entry, lib).unwrap_err().diagnostics[0].code, code);
    }
}

#[test]
fn pinned_unvisited_sources_require_independently_valid_module_and_file_paths() {
    let (compiler, _) = compiler();
    for (module, path) in [
        ("bad//name", "lib.htlk"),
        ("lib", "../lib.htlk"),
        ("lib", "lib.txt"),
    ] {
        let mut bundle = bundle_with_sources(&[("main", MAIN)]);
        let (_, mut package) = bundle.packages.pop_first().unwrap();
        package.manifest.modules.insert(module.into(), path.into());
        package
            .sources
            .insert(path.into(), r#"ir_version="0.1""#.into());
        let pin = package.digest(&Limits::default()).unwrap();
        bundle.entry.package_digest = pin;
        bundle.packages.insert(pin, package);
        assert_eq!(
            compiler
                .compile_bundle(&bundle, &catalogs())
                .unwrap_err()
                .diagnostics[0]
                .code,
            "C_SOURCE_BUNDLE"
        );
    }
}

#[test]
fn eval_rejects_wait_and_mcp_options_instead_of_silently_discarding_them() {
    let (compiler, _) = compiler();
    let source = r#"ir_version="0.1" graph test.options{inputs={} outputs={answer=integer} nodes{work=eval(integer,1)OPTIONS} edges{edge result{from=work.outputs.value to=outputs.answer}}}"#;
    let compile =
        |options: &str| compiler.compile_source(&source.replace("OPTIONS", options), &catalogs());
    compile("").unwrap();
    for (options, code) in [
        (r#"{topic="ask"}"#, "C_SCOPE"),
        ("{timeout_ms=5}", "C_SCOPE"),
        ("{retry{max_attempts=2 on=[] backoff_ms=[0]}}", "C_MCP"),
    ] {
        assert_eq!(
            compile(options).unwrap_err().diagnostics[0].code,
            code,
            "{options}"
        );
    }
}
