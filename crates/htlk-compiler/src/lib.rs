#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

/// Shared semantic analysis and structured compiler-facing diagnostics.
pub use htlk_analyzer as analyzer;
/// Canonical executable records and bounded wire construction.
pub use htlk_executable as executable;

mod compiler;
mod diagnostic;
mod input;
mod join;
pub use join::{JoinEdge, JoinEndpoint, JoinInput, JoinOperand, JoinOutput, JoinSpec};
mod lower;
mod modules;
mod parser;
#[cfg(test)]
mod tests;

pub use input::bundle::{ModuleRef, SourceBundle, SourcePackage, SourcePackageManifest};
pub use modules::{ExportIndexEntry, ExportKind, ExportSummary, ModuleInspectionSuccess};

pub use compiler::{
    CompilationArtifact, CompilationInput, CompilationSuccess, Compiler, CompilerCapabilities,
    CompilerConfig, FrontendLimits,
};
pub use diagnostic::{
    CompilationFailure, Diagnostic, DiagnosticLocation, SourceLocation, SourceMapEntry, SourceSpan,
};
pub use input::catalogs::MCPCatalogInputs;

#[test]
fn package_pins_bind_original_bytes_and_dependency_aliases() {
    use executable::{cbor::Limits, digest::Digest};
    let limits = Limits::default();
    let mut package = SourcePackage {
        manifest: SourcePackageManifest {
            package_name: "example.tools".into(),
            package_version: "1".into(),
            modules: [("entry".into(), "main.htlk".into())].into(),
            dependencies: [("lib".into(), Digest::from_bytes([3; 32]))].into(),
        },
        sources: [("main.htlk".into(), "-- entry\n".into())].into(),
    };
    let pin = package.digest(&limits).unwrap();
    let source = package.sources.get_mut("main.htlk").unwrap();
    *source = "-- entry\r\n".into();
    assert_ne!(package.digest(&limits).unwrap(), pin);
    package
        .sources
        .insert("main.htlk".into(), "-- entry\n".into());
    assert_eq!(package.digest(&limits).unwrap(), pin);
    let exact = package.manifest.dependencies.remove("lib").unwrap();
    package.manifest.dependencies.insert("other".into(), exact);
    assert_ne!(package.digest(&limits).unwrap(), pin);
}
