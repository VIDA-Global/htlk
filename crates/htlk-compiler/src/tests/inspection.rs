use super::*;

fn library(source: &str) -> (SourceBundle, ModuleRef) {
    let bundle = bundle_with_sources(&[("main", MAIN), ("library", source)]);
    let module = ModuleRef {
        package_digest: bundle.entry.package_digest,
        module_path: "library".into(),
    };
    (bundle, module)
}

#[test]
fn filtering_summaries_keeps_the_full_sorted_public_index_and_resolved_private_types() {
    let (compiler, _) = compiler();
    let (bundle, module) = library(
        r#"ir_version="0.1"
        type Hidden = string
        export prompt title(label=Hidden)="{label}"
        export task copy {
            description="π"
            inputs={arg=Hidden} outputs={result=Hidden}
            nodes{} edges{edge route{from=inputs.arg to=outputs.result}}
            limits{timeout_ms=71}
        }
        export type Visible=Hidden"#,
    );
    let inspect = |names: &[&str]| {
        let symbols = names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>();
        compiler.inspect_module(&bundle, &module, &symbols, &catalogs())
    };
    let index = inspect(&[]).unwrap();
    assert!(index.exports.is_empty());
    let report = inspect(&["title", "copy"]).unwrap();
    for view in [&index, &report] {
        let exports = view
            .available_exports
            .iter()
            .map(|e| (e.name.as_str(), e.kind))
            .collect::<Vec<_>>();
        assert_eq!(
            exports,
            [
                ("Visible", ExportKind::Type),
                ("copy", ExportKind::Task),
                ("title", ExportKind::Prompt)
            ]
        );
    }
    let [
        ExportSummary::Task {
            inputs,
            outputs,
            description,
            limits,
            ..
        },
        ExportSummary::Prompt { parameters, .. },
    ] = report.exports.as_slice()
    else {
        panic!()
    };
    let expected = Port::new(ValueType::builtin(BuiltinType::String), true);
    assert_eq!(inputs.get("arg"), Some(&expected));
    assert_eq!(outputs.get("result"), Some(&expected));
    assert_eq!(description, "π");
    assert_eq!(limits.timeout_ms(), Some(71));
    assert_eq!(parameters, &[("label".parse().unwrap(), expected)]);
    for name in ["Hidden", "unknown"] {
        assert_eq!(
            inspect(&["copy", name]).unwrap_err().diagnostics[0].code,
            "C_VISIBILITY"
        );
    }
    assert_eq!(
        inspect(&["copy", "copy"]).unwrap_err().diagnostics[0].code,
        "C_DUPLICATE"
    );
}

#[test]
fn export_budget_includes_unrequested_index_and_only_requested_type_encodings() {
    let (mut compiler, _) = compiler();
    let (bundle, module) =
        library(r#"ir_version="0.1" export type Short=string export type Longer=boolean"#);
    let index = 2 * size_of::<ExportIndexEntry>() + "ShortLonger".len();
    // Canonical CBOR text "string" has one header byte and six content bytes.
    let exact = index + size_of::<ExportSummary>() + "Short".len() + 7;
    let mut inspect = |limit, names: &[String]| {
        compiler.config.frontend.max_report_bytes = limit;
        compiler.inspect_module(&bundle, &module, names, &catalogs())
    };
    let short = ["Short".into()];
    let selected = inspect(exact, &short).unwrap();
    assert!(
        matches!(selected.exports.as_slice(),[ExportSummary::Type{name,value_type}] if name=="Short" && *value_type==ValueType::builtin(BuiltinType::String))
    );
    inspect(index, &[]).unwrap();
    for failure in [
        inspect(index - 1, &[]),
        inspect(exact - 1, &short),
        inspect(exact, &["Longer".into()]),
    ] {
        assert_eq!(failure.unwrap_err().diagnostics[0].code, "C_SOURCE_LIMIT");
    }
}
