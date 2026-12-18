//! Distinguish a malformed snapshot from an unsupported version or bad pin.
use crate::{DiagnosticLocation, MCPCatalogInputs, SourceBundle, executable::cbor::Limits};

const BUNDLE: &str = r#"{
    "format":"htlk_source_bundle","format_version":"0.1",
    "entry":{"package_digest":"PIN","module_path":"entry"},
    "packages":{"PIN":{
        "manifest":{"manifest_version":"0.1","package_name":"example.tools",
            "package_version":"1","modules":{"entry":"entry.htlk"},"dependencies":{"dep":"PIN"}},
        "sources":{"entry.htlk":"ir_version=\"0.1\""}
    }}
}"#;

#[test]
fn snapshot_errors_preserve_bundle_location_and_pin_classification() {
    let limits = Limits::default();
    let valid = BUNDLE.replace("PIN", &format!("sha256:{}", "a".repeat(64)));
    let bundle = SourceBundle::from_json(valid.as_bytes(), &limits).unwrap();
    assert_eq!(bundle.entry.module_path, "entry");
    let package = &bundle.packages[&bundle.entry.package_digest];
    assert_eq!(
        package.manifest.dependencies["dep"],
        bundle.entry.package_digest
    );
    assert_eq!(package.sources["entry.htlk"], r#"ir_version="0.1""#);
    for (from, to, code) in [
        ("htlk_source_bundle", "other", "C_VERSION"),
        (
            r#""format_version":"0.1""#,
            r#""format_version":"0.2""#,
            "C_VERSION",
        ),
        (
            r#""manifest_version":"0.1""#,
            r#""manifest_version":"0.2""#,
            "C_VERSION",
        ),
        (
            "package_digest\":\"sha256",
            "package_digest\":\"bad",
            "C_PACKAGE_PIN",
        ),
        ("packages\":{\"sha256", "packages\":{\"bad", "C_PACKAGE_PIN"),
        ("dep\":\"sha256", "dep\":\"bad", "C_PACKAGE_PIN"),
        ("dependencies", "unknown", "C_SOURCE_BUNDLE"),
        (
            "\"entry.htlk\":\"ir",
            "\"entry.htlk\":null,\"entry.htlk\":\"ir",
            "C_SOURCE_BUNDLE",
        ),
    ] {
        let text = valid.replace(from, to);
        let failure = SourceBundle::from_json(text.as_bytes(), &limits).unwrap_err();
        let [error] = failure.diagnostics.as_slice() else {
            panic!("{failure}")
        };
        assert_eq!(error.code, code, "{from}");
        assert_eq!(
            error.location,
            DiagnosticLocation::SourceBundlePath(String::new())
        );
    }
}

const CATALOGS: &str = r#"{
    "tools":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25",
        "servers":{},"schema_documents":{"https://example.org/schema":true},"tools":[]},
    "resources":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25",
        "servers":{},"schema_documents":{},"resources":[],"templates":[]},
    "prompts":{"catalog_version":"0.1","mcp_protocol_version":"2025-11-25",
        "servers":{},"schema_documents":{},"prompts":[]}
}"#;

#[test]
fn catalog_reuse_rechecks_both_canonical_bytes_and_nesting() {
    let catalog = MCPCatalogInputs::from_json(CATALOGS.as_bytes(), &Limits::default()).unwrap();
    let bytes = CATALOGS
        .split_ascii_whitespace()
        .map(str::len)
        .sum::<usize>();
    let exact = Limits {
        max_document_bytes: bytes,
        max_depth: 3,
    };
    catalog.check_limits(&exact).unwrap();
    for smaller in [
        Limits {
            max_document_bytes: bytes - 1,
            ..exact
        },
        Limits {
            max_depth: 2,
            ..exact
        },
    ] {
        let error = catalog.check_limits(&smaller).unwrap_err();
        assert_eq!(error.diagnostics[0].code, "C_SOURCE_LIMIT");
    }
}

#[test]
fn catalog_admission_checks_unselected_resources_and_protocol_versions() {
    let limits = Limits::default();
    MCPCatalogInputs::from_json(CATALOGS.as_bytes(), &limits).unwrap();
    for (from, to, code) in [
        ("0.1", "0.2", "C_VERSION"),
        ("2025-11-25", "2025-11-24", "C_VERSION"),
        ("https://example.org/schema", "relative", "C_SCHEMA"),
        ("true", "42", "C_SCHEMA"),
        ("\"servers\":{}", "\"servers\":{\"\":{}}", "C_MCP"),
        ("\"servers\":{}", "\"servers\":{\"example\":{}}", "C_MCP"),
        ("\"templates\":[]", "\"templates\":{}", "C_MCP"),
        ("\"tools\":[]", "\"tools\":[],\"tools\":[]", "C_MCP"),
        ("\"prompts\":[]", "\"prompts\":[],\"extra\":false", "C_MCP"),
    ] {
        let text = CATALOGS.replacen(from, to, 1);
        let failure = MCPCatalogInputs::from_json(text.as_bytes(), &limits).unwrap_err();
        assert_eq!(failure.diagnostics[0].code, code, "{from} → {to}");
    }
}
