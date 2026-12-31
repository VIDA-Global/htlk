//! Compiler configuration and common final artifact admission.
mod admission;
mod standard;
use crate::executable::{cbor::Limits, digest::Digest};
use crate::{Diagnostic, SourceMapEntry};
use crate::{
    MCPCatalogInputs,
    analyzer::{AnalysisSession, NativeSchemaOptions},
    diagnostic::{Result, analysis, fail},
    executable::*,
};
use std::collections::BTreeMap;

/// Frontend ceilings, separate from per-record codec/analysis ceilings.
#[derive(Clone, Debug)]
pub struct FrontendLimits {
    /// Aggregate source UTF-8 bytes.
    pub max_source_bytes: usize,
    /// Total supplied packages.
    pub max_packages: usize,
    /// Total mapped modules.
    pub max_modules: usize,
    /// Maximum dependency/import/recursive frontend depth.
    pub max_depth: usize,
    /// Tokens per request.
    pub max_tokens: usize,
    /// Maximum report/provenance bytes.
    pub max_report_bytes: usize,
    /// Aggregate frontend traversal work.
    pub max_work: usize,
    /// Cumulative normalized intermediate bytes, including expanded aliases.
    pub max_intermediate_bytes: usize,
}

impl Default for FrontendLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 256 * 1024 * 1024,
            max_packages: 16_384,
            max_modules: 65_536,
            max_depth: 64,
            max_tokens: 10_000_000,
            max_report_bytes: 256 * 1024 * 1024,
            max_work: 100_000_000,
            max_intermediate_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// Trusted, fixed compiler build/host selections. Input source cannot modify them.
#[derive(Clone, Debug)]
pub struct CompilerConfig {
    /// Exact linked interpretation.
    pub profile: ExecutionProfile,
    /// Exact selected policy bytes.
    pub policy: PolicyDocument,
    /// Complete linked library manifests keyed by implementation digest.
    pub libraries: BTreeMap<Digest, Library>,
    /// Trusted result interpretations keyed by (compound server, original descriptor).
    /// Unlisted selections use the complete default ToolResultPolicy.
    pub mcp_result_policies: BTreeMap<(Digest, Digest), ToolResultPolicy>,
    /// Explicit adopted schema/evidence documents by exact content identity.
    /// Only reached documents enter an executable; no provider discovery occurs.
    pub mcp_result_documents: BTreeMap<Digest, JsonDocument>,
    /// Executable and derived analysis limits.
    pub limits: Limits,
    /// Native schema backend controls.
    pub schema_options: NativeSchemaOptions,
    /// Source and report ceilings.
    pub frontend: FrontendLimits,
    /// Trusted host support for hard token/cost ceilings.
    pub capabilities: CompilerCapabilities,
}

/// Hard metering capabilities promised by the fixed host integration.
#[derive(Clone, Copy, Debug, Default)]
pub struct CompilerCapabilities {
    /// Trusted token accounting can enforce a hard budget.
    pub hard_token_limit: bool,
    /// Trusted cost accounting can enforce a hard budget.
    pub hard_cost_limit: bool,
}

/// Complete checked compiler output. Reports do not affect executable identity.
/// Authoritative artifact fields are readable through an immutable view; they
/// cannot be replaced independently of the retained analysis.
///
/// ```compile_fail
/// fn replace_bytes(output: &mut htlk_compiler::CompilationSuccess) {
///     output.executable_bytes.clear();
/// }
/// ```
#[derive(Clone)]
pub struct CompilationSuccess {
    artifact: CompilationArtifact,
    /// Nonfatal semantic reports.
    pub diagnostics: Vec<Diagnostic>,
    /// Source associations; empty for canonical input.
    pub source_map: Vec<SourceMapEntry>,
    /// Retained authored descriptions keyed by canonical pointer.
    pub documentation: BTreeMap<String, String>,
    analysis: std::sync::Arc<crate::analyzer::AnalyzedDocument>,
}

/// Detached compiler artifact data. While attached to [`CompilationSuccess`],
/// this view is read-only so its document, bytes, identity and analysis agree.
/// Consume the compilation with [`CompilationSuccess::into_artifact`] to obtain
/// independently owned data without retaining a semantic-analysis association.
#[derive(Clone, Debug)]
pub struct CompilationArtifact {
    /// Authoritative normalized executable document.
    pub canonical_document: CanonicalDocument,
    /// Deterministic fingerprinted CBOR envelope.
    pub executable_bytes: Vec<u8>,
    /// Envelope identity.
    pub fingerprint: Digest,
}

impl std::ops::Deref for CompilationSuccess {
    type Target = CompilationArtifact;

    fn deref(&self) -> &Self::Target {
        &self.artifact
    }
}

impl std::fmt::Debug for CompilationSuccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompilationSuccess")
            .field("canonical_document", &self.canonical_document)
            .field("fingerprint", &self.fingerprint)
            .field("diagnostics", &self.diagnostics)
            .field("source_map", &self.source_map)
            .field("documentation", &self.documentation)
            .finish_non_exhaustive()
    }
}

impl CompilationSuccess {
    /// Borrows the authoritative normalized document.
    pub fn canonical_document(&self) -> &CanonicalDocument {
        &self.artifact.canonical_document
    }

    /// Borrows the exact deterministic executable envelope bytes.
    pub fn executable_bytes(&self) -> &[u8] {
        &self.artifact.executable_bytes
    }

    /// Exact envelope identity shared with the retained analysis.
    pub fn fingerprint(&self) -> Digest {
        self.artifact.fingerprint
    }

    /// Consumes the result and detaches its authoritative data from analysis and
    /// reports. Further changes to that data make no semantic-admission claim.
    pub fn into_artifact(self) -> CompilationArtifact {
        self.artifact
    }

    /// Immutable semantic report for the exact document analyzed at compilation.
    /// Includes inferred expressions, checked value boundaries, runtime obligations,
    /// binding uniqueness plans and structural bounds. It is never serialized proof.
    pub fn analysis(&self) -> &crate::analyzer::AnalyzedDocument {
        &self.analysis
    }
}

/// Reusable compiler with immutable trusted configuration; performs no I/O.
pub struct Compiler {
    pub(crate) config: CompilerConfig,
    pub(crate) standard: Option<standard::Bundle>,
    pub(crate) default_mcp_retry: RetryPolicy,
}

/// The three normative compilation input forms.
pub enum CompilationInput<'a> {
    /// One standalone source string.
    SourceText(&'a str),
    /// Finite package snapshots and selected entry.
    SourceBundle(&'a crate::SourceBundle),
    /// An untrusted normalized document to revalidate.
    CanonicalDocument(CanonicalDocument),
}

impl<'a> From<&'a str> for CompilationInput<'a> {
    fn from(v: &'a str) -> Self {
        Self::SourceText(v)
    }
}

impl<'a> From<&'a crate::SourceBundle> for CompilationInput<'a> {
    fn from(v: &'a crate::SourceBundle) -> Self {
        Self::SourceBundle(v)
    }
}

impl From<CanonicalDocument> for CompilationInput<'_> {
    fn from(v: CanonicalDocument) -> Self {
        Self::CanonicalDocument(v)
    }
}

impl Compiler {
    /// Immutable fixed selections used by every request.
    pub fn config(&self) -> &CompilerConfig {
        &self.config
    }

    /// Compiles source, a finite source bundle, or a canonical document.
    ///
    /// # Errors
    /// Returns structured diagnostics; failure never contains a partial executable.
    pub fn compile_ir<'a>(
        &self,
        input: impl Into<CompilationInput<'a>>,
        catalogs: &MCPCatalogInputs,
    ) -> Result<CompilationSuccess> {
        match input.into() {
            CompilationInput::SourceText(s) => self.compile_source(s, catalogs),
            CompilationInput::SourceBundle(b) => self.compile_bundle(b, catalogs),
            CompilationInput::CanonicalDocument(d) => self.compile_document(d, catalogs),
        }
    }

    /// Validates fixed compiler selections and resource ceilings.
    ///
    /// # Errors
    /// Rejects mismatched policy identities, invalid manifests/options or limits.
    pub fn new(config: CompilerConfig) -> Result<Self> {
        Self::with_default_mcp_retry(config, RetryPolicy::default())
    }

    /// Selects the policy emitted when an MCP operation omits its retry clause.
    ///
    /// # Errors
    /// Rejects invalid compiler settings or a policy outside the codec budget.
    pub fn with_default_mcp_retry(
        config: CompilerConfig,
        default_mcp_retry: RetryPolicy,
    ) -> Result<Self> {
        admission::config(&config)?;
        let standard = standard::Bundle::resolve(&config);
        default_mcp_retry
            .to_value(&config.limits)
            .map_err(crate::diagnostic::policy)?;
        Ok(Self {
            config,
            standard,
            default_mcp_retry,
        })
    }

    pub(crate) fn tool_result_policy(
        &self,
        server: &ServerIdentity,
        descriptor: Digest,
    ) -> Result<ToolResultPolicy> {
        let key = (
            server
                .digest(&self.config.limits)
                .map_err(crate::diagnostic::mcp)?,
            descriptor,
        );
        Ok(self
            .config
            .mcp_result_policies
            .get(&key)
            .cloned()
            .unwrap_or_default())
    }

    /// Revalidates canonical input against this compiler and current catalogs.
    ///
    /// # Errors
    /// Returns exact-profile/catalog/manifest, semantic or serialization diagnostics.
    pub fn compile_document(
        &self,
        document: CanonicalDocument,
        catalogs: &MCPCatalogInputs,
    ) -> Result<CompilationSuccess> {
        let l = &self.config.limits;
        catalogs.check_limits(l)?;
        document
            .to_value(l)
            .map_err(crate::diagnostic::serialization)?;
        self.admit(document.fields(), catalogs)?;
        self.compile_admitted(document, None)
    }

    // Only for Session::document, which just constructed and bounded the
    // canonical representation under this compiler's own limits. External
    // documents always enter through compile_document above.
    pub(crate) fn compile_lowered(
        &self,
        document: CanonicalDocument,
        catalogs: &MCPCatalogInputs,
        session: &mut AnalysisSession,
    ) -> Result<CompilationSuccess> {
        catalogs.check_limits(&self.config.limits)?;
        self.admit(document.fields(), catalogs)?;
        self.compile_admitted(document, Some(session))
    }

    fn compile_admitted(
        &self,
        document: CanonicalDocument,
        session: Option<&mut AnalysisSession>,
    ) -> Result<CompilationSuccess> {
        let l = &self.config.limits;
        // Analysis consumes its input. Retain the bounded representation for
        // structured error conversion; it never becomes a second authority.
        let (analyzed, envelope) = match session {
            Some(session) => session.analyze_with_envelope(document.clone()),
            None => AnalysisSession::new(self.config.schema_options, l)
                .analyze_with_envelope(document.clone()),
        }
        .map_err(|e| match e.diagnostic(&document, l) {
            Ok(d) => crate::CompilationFailure {
                diagnostics: vec![analysis(d)],
            },
            Err(cause) => fail("C_SERIALIZATION", cause),
        })?;
        let mut diagnostics = analyzed
            .diagnostics()
            .iter()
            .cloned()
            .map(analysis)
            .collect::<Vec<_>>();
        crate::diagnostic::sort(&mut diagnostics);
        if crate::diagnostic::diagnostic_bytes(&diagnostics) > self.config.frontend.max_report_bytes
        {
            return Err(fail("C_SOURCE_LIMIT", "diagnostic report limit exceeded"));
        }
        let executable_bytes = envelope
            .encode(l)
            .map_err(crate::diagnostic::serialization)?;
        Ok(CompilationSuccess {
            artifact: CompilationArtifact {
                canonical_document: document,
                fingerprint: envelope.fingerprint(),
                executable_bytes,
            },
            diagnostics,
            source_map: vec![],
            documentation: BTreeMap::new(),
            analysis: std::sync::Arc::new(analyzed),
        })
    }
}
