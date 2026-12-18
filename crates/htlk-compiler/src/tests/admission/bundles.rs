use super::*;

#[test]
fn even_unselected_modules_consume_the_package_module_and_utf8_source_budgets() {
    let (mut compiler, _) = compiler();
    let extra = "ir_version=\"0.1\"\n# π\n";
    let bundle = bundle_with_sources(&[("main", MAIN), ("other", extra)]);
    let total = MAIN.len() + extra.len();
    let compile = |modules, bytes| {
        let mut config = compiler.config().clone();
        config.frontend.max_modules = modules;
        config.frontend.max_source_bytes = bytes;
        Compiler::new(config)
            .unwrap()
            .compile_bundle(&bundle, &catalogs())
    };
    let exact = compile(2, total).unwrap();
    assert_eq!(
        compile(3, total + 1).unwrap().fingerprint,
        exact.fingerprint
    );
    for (modules, bytes) in [(1, total), (2, total - 1), (2, total - 2)] {
        let error = compile(modules, bytes).unwrap_err();
        assert_eq!(error.diagnostics[0].code, "C_SOURCE_LIMIT");
    }
    compiler.config.frontend.max_source_bytes = MAIN.len();
    compiler.compile_source(MAIN, &catalogs()).unwrap();
    compiler.config.frontend.max_source_bytes -= 1;
    let error = compiler.compile_source(MAIN, &catalogs()).unwrap_err();
    assert_eq!(error.diagnostics[0].code, "C_SOURCE_LIMIT");
}

#[test]
fn a_correct_package_pin_does_not_authorize_illegal_manifest_names_or_aliases() {
    let (compiler, _) = compiler();
    let library = bundle_with_sources(&[("main", r#"ir_version="0.1""#)]);
    let build = |name: &str, version: &str, alias: &str| {
        let mut bundle = bundle_with_sources(&[("main", MAIN)]);
        let (_, mut package) = bundle.packages.pop_first().unwrap();
        package.manifest.package_name = name.into();
        package.manifest.package_version = version.into();
        package
            .manifest
            .dependencies
            .insert(alias.into(), library.entry.package_digest);
        let pin = package.digest(&Limits::default()).unwrap();
        bundle.entry.package_digest = pin;
        bundle.packages.insert(pin, package);
        bundle.packages.extend(library.packages.clone());
        compiler.compile_bundle(&bundle, &catalogs())
    };
    build("pkg.main", "1", "lib").unwrap();
    for (name, version, alias) in [
        ("pkg..main", "1", "lib"),
        ("pkg.main", "", "lib"),
        ("pkg.main", "1", "self"),
        ("pkg.main", "1", "a.b"),
    ] {
        let error = build(name, version, alias).unwrap_err();
        assert_eq!(error.diagnostics[0].code, "C_SOURCE_BUNDLE");
        assert!(matches!(
            error.diagnostics[0].location,
            DiagnosticLocation::SourceBundlePath(_)
        ));
    }
}
