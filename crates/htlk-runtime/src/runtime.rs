//! Authenticated host-facing registration over immutable native admission.
#[cfg(test)]
mod tests;

use crate::{
    ExecutableVerificationError, NativeRegistry, VerifiedExecutable,
    artifact::{ArtifactError, ArtifactMetadata, AuthorizedValue},
    clock::{CoordinatorClock, SystemClock},
    failure::{FailureBoundary, FailureCode, RuntimeFailure},
    identity::ArtifactId,
    records::{RuntimeRecordError, SecurityLabels},
    store::{Store, StoreError},
    verify_executable_owned,
};
use htlk_executable::{
    Identifier,
    cbor::{self, Limits, Map, Value},
    digest::Digest,
    record_accounting::RecordAccounting,
};
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex},
};

/// Identity established by the embedding transport/session. Construction does not
/// authenticate a user; the trusted host must supply its actual caller identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostContext {
    principal: String,
}

impl HostContext {
    /// Bounds and retains an authenticated host identity without normalization.
    ///
    /// # Errors
    /// Returns invalid codec configuration or principal size limits.
    pub fn new(principal: String, limits: &Limits) -> Result<Self, RuntimeError> {
        RecordAccounting::new(limits)?
            .text(&principal, 0)
            .map_err(RuntimeError::invalid_input)?;
        Ok(Self { principal })
    }

    /// Exact authenticated user/service identity supplied by the host.
    pub fn principal(&self) -> &str {
        &self.principal
    }
}

/// Detached producer evidence, outside executable semantic identity. The trusted
/// deployment policy interprets its format and verifies its contents and signer.
#[derive(Clone, PartialEq, Eq)]
pub struct Attestation {
    /// Deployment-selected evidence format.
    pub format: String,
    /// Opaque detached evidence bytes, never an authorization claim by themselves.
    pub evidence: Vec<u8>,
}

impl fmt::Debug for Attestation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attestation")
            .field("format", &self.format)
            .field("evidence_bytes", &self.evidence.len())
            .finish()
    }
}

/// An action requested of current deployment authorization.
#[non_exhaustive]
pub enum Authorization<'a> {
    /// Publish detached source diagnostics; cannot change executable semantics.
    AttachSource {
        /// Registered graph being annotated.
        fingerprint: Digest,
        /// Bounded source report.
        source: &'a crate::source::SourceSidecar,
        /// Trusted frozen metadata protection.
        labels: &'a SecurityLabels,
    },
    /// Inspect one protected detached report under current grants.
    ReadSource {
        /// Registered executable identity.
        fingerprint: Digest,
        /// Immutable attachment identity.
        provenance: Digest,
        /// Frozen source metadata protection.
        labels: &'a SecurityLabels,
    },
    /// Expire an accepted artifact after all retention protections settle.
    ExpireArtifact {
        /// Immutable value/provenance and trusted protection.
        metadata: &'a ArtifactMetadata,
    },
    /// Collect unreferenced physical bytes; cannot delete retained artifacts.
    CollectGarbage,
    /// Install a registered additive graph around existing work.
    ExtendRun {
        /// Target run.
        run_id: &'a crate::identity::RunId,
        /// Expected current executable.
        expected_fingerprint: Digest,
        /// Proposed registered executable.
        composed_fingerprint: Digest,
    },
    /// Store a fully structurally verified executable after checking producer trust.
    RegisterGraph {
        /// Exact admitted document/profile. No node executes during registration.
        executable: &'a VerifiedExecutable<'static>,
        /// Detached evidence to verify independently of structural admission.
        attestations: &'a [Attestation],
    },
    /// Inspect a registered graph's definitions and checked plans.
    InspectGraph {
        /// Exact requested graph identity.
        fingerprint: Digest,
    },
    /// Read an accepted value under its immutable protection/provenance.
    ReadArtifact {
        /// Verified accepted metadata, before loading value bytes.
        metadata: &'a ArtifactMetadata,
    },
    /// Start work under the exact registered graph and requested ceilings.
    StartRun {
        /// Selected registered executable.
        fingerprint: Digest,
        /// Normalized caller ceilings; an empty record inherits trusted defaults.
        limits: &'a htlk_executable::ExecutionLimits,
    },
    /// Read protected data/control through a scope boundary, in addition to the
    /// underlying artifact's independent authorization check.
    ReadBoundary {
        /// Actual target run.
        run_id: &'a crate::identity::RunId,
        /// Boundary instance, not an authored display path.
        scope_instance_id: crate::identity::ScopeInstanceId,
        /// Trusted conservative boundary/source protection.
        labels: &'a SecurityLabels,
    },
    /// Resolve an authenticated typed input wait.
    SubmitReply {
        /// Trusted reply authority frozen at request creation.
        authority: &'a str,
        /// Frozen host policy version; current grants are still checked.
        policy_version: &'a str,
        /// Principal on whose behalf the question was opened.
        requesting_principal: &'a str,
        /// Source routing label, never itself an authority grant.
        topic: &'a str,
        /// Run containing this request.
        run_id: &'a crate::identity::RunId,
        /// Exact wait identity.
        wait_id: crate::identity::WaitId,
        /// Trusted request/outcome protection.
        labels: &'a SecurityLabels,
    },
    /// Intentionally stop a nonterminal run.
    CancelRun {
        /// Exact target run.
        run_id: &'a crate::identity::RunId,
    },
    /// Inspect run/node metadata under its protection boundary.
    InspectRun {
        /// Exact target run.
        run_id: &'a crate::identity::RunId,
        /// Conservative result/outcome protection.
        labels: &'a SecurityLabels,
    },
    /// Send the exact frozen compound MCP action under current transfer policy.
    DispatchMcp {
        /// Exact method and frozen native protocol parameters, for operation and
        /// argument/resource-scope checks before any connection or send.
        method: &'a str,
        /// Parameters are data; they cannot assert their own grants.
        parameters: &'a Value,
        /// Exact canonical JSON parameter encoding captured before dispatch.
        encoded_parameters: &'a [u8],
        /// Verified invocation-stable protocol key if configured.
        idempotency_key: Option<&'a str>,
        /// Exact compiled selection, not an alias or tool-name hint.
        binding: &'a htlk_executable::McpBinding,
        /// Stable occurrence.
        invocation: crate::identity::InvocationId,
        /// Frozen typed input identity.
        input_hash: Digest,
        /// All input/guard/boundary protection.
        labels: &'a SecurityLabels,
        /// Expanded requested URI if applicable.
        resource_uri: Option<&'a str>,
    },
    /// Authorize every returned resource URI before accepting its snapshot.
    ReadResource {
        /// Exact fixed or expanded URI whose response is being accepted.
        requested_uri: &'a str,
        /// Exact server/operation.
        binding: &'a htlk_executable::McpBinding,
        /// Actual returned URI.
        uri: &'a str,
    },
    /// Resolve an exact-action approval using actual authenticated approver grants.
    Approve {
        /// Requested trusted authority, not ordinary approval-like graph data.
        authority: &'a str,
        /// Principal whose exact action is being approved.
        requesting_principal: &'a str,
        /// Request and previously accepted disposition protection.
        labels: &'a SecurityLabels,
        /// Target run.
        run_id: &'a crate::identity::RunId,
        /// Immutable generation.
        wait_id: crate::identity::WaitId,
        /// Exact request identity.
        request_digest: Digest,
    },
}

/// Trusted host policy. Implementations authenticate evidence and evaluate grants;
/// ordinary graph data cannot implement or replace this policy. Registration trust
/// never permits invalid bytes to bypass complete independent verification.
pub trait RuntimePolicy: Send + Sync {
    /// Trusted source/description classification, never supplied as graph authority.
    ///
    /// # Errors
    /// Returns a redacted classification failure before attaching metadata.
    fn source_labels(
        &self,
        _context: &HostContext,
        _fingerprint: Digest,
        _source: &crate::source::SourceSidecar,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }

    /// Selects trusted reply authority for an admitted request. A topic or an
    /// approval-like data field cannot select its own grants.
    ///
    /// # Errors
    /// Returns a redacted routing/authorization failure before a wait opens.
    fn wait_policy(
        &self,
        _context: &HostContext,
        _fingerprint: Digest,
        _node: Digest,
        _topic: &str,
        _request: &Value,
    ) -> Result<crate::execution::WaitPolicy, RuntimeFailure> {
        Ok(crate::execution::WaitPolicy::default())
    }

    /// Classifies an authenticated external input reply. The runtime persists these
    /// labels and carries them through control influence and accepted outputs.
    ///
    /// # Errors
    /// Returns a redacted trusted classification/policy failure.
    fn reply_labels(
        &self,
        _context: &HostContext,
        _run: &crate::identity::RunId,
        _wait: crate::identity::WaitId,
        _value: &Value,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }

    /// Classifies an authenticated exact-action disposition without turning its
    /// decision into graph data or granting authority through ordinary fields.
    ///
    /// # Errors
    /// Returns a redacted trusted classification/policy failure.
    fn approval_labels(
        &self,
        _context: &HostContext,
        _run: &crate::identity::RunId,
        _wait: crate::identity::WaitId,
        _request: &Value,
        _allow: bool,
    ) -> Result<SecurityLabels, RuntimeFailure> {
        Ok(SecurityLabels::default())
    }

    /// Authorizes an authenticated principal's exact action. Registration must also
    /// enforce any required detached-signature/producer policy here.
    ///
    /// # Errors
    /// Returns a fixed redacted policy failure.
    fn authorize(
        &self,
        context: &HostContext,
        action: Authorization<'_>,
    ) -> Result<(), RuntimeFailure>;

    /// Authorizes a trusted host to submit its durably saved original graph MCP
    /// response. Inspection, attachment and dispatch authorization do not grant
    /// this permission. The default denies recovery.
    ///
    /// # Errors
    /// Returns a redacted current-policy failure.
    fn authorize_graph_mcp_recovery(
        &self,
        _context: &HostContext,
        _recovery: crate::mcp::McpGraphRecovery<'_>,
    ) -> Result<(), RuntimeFailure> {
        Err(RuntimeFailure::new(FailureCode::Policy))
    }

    /// Assigns trusted ingress/boundary labels when run inputs are admitted. None
    /// represents actual absence, not null. Values cannot assign their own
    /// protection through fields such as `security_labels`.
    ///
    /// # Errors
    /// Returns a redacted policy failure.
    fn input_labels(
        &self,
        context: &HostContext,
        fingerprint: Digest,
        port: &Identifier,
        value: Option<&Value>,
    ) -> Result<SecurityLabels, RuntimeFailure>;

    /// Additional trusted principal ceilings. Omission inherits; it does not grant
    /// effects or replace authorize. Hard external limits still require enforcement.
    ///
    /// # Errors
    /// Returns a redacted current-policy failure.
    fn execution_limits(
        &self,
        _context: &HostContext,
    ) -> Result<htlk_executable::ExecutionLimits, RuntimeFailure> {
        Ok(htlk_executable::ExecutionLimits::new())
    }

    /// Trusted operation replay, approval and external protection facts. Defaults
    /// permit no replay and request no approval; authorize still gates dispatch.
    ///
    /// # Errors
    /// Returns a redacted current-policy failure.
    fn mcp_policy(
        &self,
        _context: &HostContext,
        _binding: &htlk_executable::McpBinding,
    ) -> Result<crate::mcp::McpPolicy, RuntimeFailure> {
        Ok(crate::mcp::McpPolicy {
            policy_version: "0.1".into(),
            ..Default::default()
        })
    }

    /// Selects replay, approval and result protection for the exact frozen request.
    /// Implementations can require approval by amount/path or enforce an actual
    /// server-supported read/dry-run contract. Data never grants its own authority.
    /// The default delegates to the compound-operation policy.
    ///
    /// # Errors
    /// Returns a redacted current-policy failure.
    fn mcp_policy_for_request(
        &self,
        context: &HostContext,
        binding: &htlk_executable::McpBinding,
        _parameters: &Value,
    ) -> Result<crate::mcp::McpPolicy, RuntimeFailure> {
        self.mcp_policy(context, binding)
    }
}

/// Trusted service admission/cache ceilings. Per-run execution limits are separate.
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Complete canonical executable/metadata bounds.
    pub limits: Limits,
    /// Maximum cached admitted executables; zero disables the cache. Individual
    /// analysis bounds remain in force, without promising exact process heap usage.
    pub max_cached_executables: usize,
    /// Trusted deployment ceilings in addition to the selected profile/run graph.
    pub execution_limits: htlk_executable::ExecutionLimits,
    /// Advertised host receipt lifetime in milliseconds, positive and finite.
    pub idempotency_retention_ms: u64,
    /// Minimum artifact/history audit window after terminal completion, at least
    /// the advertised host receipt lifetime. Expiry is explicit, never implicit.
    pub audit_retention_ms: u64,
    /// Finite cooperative MCP cancellation/connection cleanup grace.
    pub cancellation_grace_ms: u64,
}

/// Additional runtime cache and speculative execution budgets.
#[derive(Clone, Debug)]
pub struct RuntimeOptions {
    /// Deployment ceiling for cached executables.
    pub cache_ceiling: usize,
    /// Positive bound on rebuildable scheduler observations.
    pub max_quiescent_runs: usize,
    /// Speculative batch budget; overflow falls back to single steps.
    pub max_draft_bytes: usize,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            cache_ceiling: 4096,
            max_quiescent_runs: 65_536,
            max_draft_bytes: 32 * 1024 * 1024,
        }
    }
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            max_cached_executables: 256,
            execution_limits: htlk_executable::ExecutionLimits::new(),
            idempotency_retention_ms: 24 * 60 * 60 * 1000,
            audit_retention_ms: 24 * 60 * 60 * 1000,
            cancellation_grace_ms: 100,
        }
    }
}

/// Local scheduling and optimistic consistency budgets for one runtime.
/// These limits never authorize another external attempt.
#[derive(Clone, Debug)]
pub struct RuntimeTuning {
    /// Positive deployment ceiling for `ExecutionConfig::pure_batch_steps`.
    /// Up to 64 decisions can share a commit using multiple outbox records.
    pub max_pure_batch_steps: usize,
    /// Elapsed time checked between pure decisions. Zero yields after one.
    pub batch_slice: std::time::Duration,
    /// Guard lookup allowance within the draft and codec budgets.
    /// A draft that cannot fit falls back to single-step execution.
    pub max_guard_index_bytes: usize,
    /// Positive total attempts to inspect a stable run, node or history page.
    pub inspection_attempts: usize,
    /// Positive total installation attempts when the journal advances concurrently.
    pub extension_attempts: usize,
}

impl Default for RuntimeTuning {
    fn default() -> Self {
        Self {
            max_pure_batch_steps: crate::execution::MAX_PURE_STEPS,
            batch_slice: std::time::Duration::from_millis(250),
            max_guard_index_bytes: 8 * 1024 * 1024,
            inspection_attempts: 64,
            extension_attempts: 64,
        }
    }
}

/// Logical immutable graph-registration result; provenance is stored separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRegistration {
    /// Exact canonical envelope fingerprint.
    pub fingerprint: Digest,
    /// Authored canonical graph ID.
    pub graph_id: String,
}

/// Runtime host service, retaining immutable native implementations and current
/// trusted policy. Registration executes no graph work. Execution consumers build
/// on the same admitted-cache/storage boundary.
pub struct Runtime {
    pub(crate) store: Store,
    pub(crate) data: Option<crate::store::DataStore>,
    pub(crate) registry: Arc<NativeRegistry>,
    pub(crate) policy: Arc<dyn RuntimePolicy>,
    pub(crate) config: RuntimeConfig,
    pub(crate) options: RuntimeOptions,
    pub(crate) tuning: RuntimeTuning,
    pub(crate) clock: Arc<dyn CoordinatorClock>,
    cache: Mutex<BTreeMap<Digest, CachedExecutable>>,
    pub(crate) execution: Mutex<Option<actix::WeakAddr<crate::execution::Supervisor>>>,
    pub(crate) processing: Option<Arc<dyn crate::execution::ProcessingBudget>>,
    pub(crate) boundaries: Option<tokio::sync::mpsc::Sender<crate::execution::ExecutionBoundary>>,
    pub(crate) inspection: Option<crate::Inspector>,
    pub(crate) mcp: Option<Arc<dyn crate::mcp::McpAdapter>>,
    pub(crate) mcp_control: crate::mcp::control::McpControl,
    // Rebuildable scheduler observation: valid only at this exact journal sequence
    // and before the earliest timer. Never serialized or used to execute work.
    pub(crate) quiescent: Mutex<BTreeMap<crate::identity::RunId, (i64, i64)>>,
}

struct CachedExecutable {
    graph: Arc<VerifiedExecutable<'static>>,
    // A verified management registration cannot serve execution or recovery
    // until its exact envelope has been durably pinned in the execution store.
    awaiting_pin: Option<Vec<u8>>,
}

impl RuntimeConfig {
    fn validate(&self, options: &RuntimeOptions) -> Result<(), RuntimeError> {
        self.limits.validate()?;
        self.execution_limits
            .to_value(&self.limits)
            .map_err(|_| RuntimeError::failure(FailureCode::Profile))?;
        if self.max_cached_executables > options.cache_ceiling
            || options.max_quiescent_runs == 0
            || !self.valid_retention()
            || !self.valid_grace()
        {
            return Err(RuntimeError::failure(FailureCode::Profile));
        }
        Ok(())
    }

    fn valid_retention(&self) -> bool {
        self.idempotency_retention_ms > 0
            && self.idempotency_retention_ms <= i64::MAX as u64
            && self.audit_retention_ms >= self.idempotency_retention_ms
            && self.audit_retention_ms <= i64::MAX as u64
    }

    fn valid_grace(&self) -> bool {
        self.cancellation_grace_ms > 0
            && self.cancellation_grace_ms <= i64::MAX as u64
            && std::time::Instant::now()
                .checked_add(std::time::Duration::from_millis(self.cancellation_grace_ms))
                .is_some()
    }
}

impl Runtime {
    /// Constructs a service from trusted store, immutable registry and host policy.
    ///
    /// # Errors
    /// Returns unsupported codec configuration or cache limits.
    pub fn new(
        store: impl Into<Store>,
        registry: Arc<NativeRegistry>,
        policy: Arc<dyn RuntimePolicy>,
        config: RuntimeConfig,
    ) -> Result<Self, RuntimeError> {
        Self::with_options(store, registry, policy, config, RuntimeOptions::default())
    }

    /// Constructs a service with explicit runtime budgets.
    ///
    /// # Errors
    /// Rejects unsupported limits or inconsistent cache settings.
    pub fn with_options(
        store: impl Into<Store>,
        registry: Arc<NativeRegistry>,
        policy: Arc<dyn RuntimePolicy>,
        config: RuntimeConfig,
        options: RuntimeOptions,
    ) -> Result<Self, RuntimeError> {
        config.validate(&options)?;
        Ok(Self {
            options,
            tuning: RuntimeTuning::default(),
            store: store.into(),
            data: None,
            registry,
            policy,
            config,
            clock: Arc::new(SystemClock),
            cache: Mutex::new(BTreeMap::new()),
            execution: Mutex::new(None),
            processing: None,
            boundaries: None,
            inspection: None,
            mcp: None,
            mcp_control: Default::default(),
            quiescent: Mutex::new(BTreeMap::new()),
        })
    }

    /// Select scheduling and consistency budgets before sharing this runtime.
    ///
    /// # Errors
    /// Rejects zero attempt counts or a batch ceiling outside 1 through 64.
    pub fn with_tuning(mut self, tuning: RuntimeTuning) -> Result<Self, RuntimeError> {
        if tuning.inspection_attempts == 0
            || tuning.extension_attempts == 0
            || !(1..=crate::execution::MAX_PURE_STEPS).contains(&tuning.max_pure_batch_steps)
        {
            return Err(RuntimeError::failure(FailureCode::Profile));
        }
        self.tuning = tuning;
        Ok(self)
    }

    /// Attach the registration and routing database bound to this execution
    /// owner. Without it a split runtime can recover and inspect accepted runs,
    /// but cannot accept new work or register executable definitions.
    ///
    /// # Errors
    /// Rejects a different management namespace or a combined legacy store.
    pub fn with_data_store(mut self, data: crate::store::DataStore) -> Result<Self, RuntimeError> {
        if self.store.binding.as_ref().map(|b| b.management.as_str()) != Some(data.namespace()) {
            return Err(StoreError::Conflict.into());
        }
        self.data = Some(data);
        Ok(self)
    }

    pub(crate) fn registrations(&self) -> Result<&Store, RuntimeError> {
        match (&self.store.binding, &self.data) {
            (None, _) => Ok(&self.store),
            (Some(_), Some(data)) => Ok(&data.registry),
            (Some(_), None) => Err(StoreError::Closed.into()),
        }
    }

    /// Selects an explicit trusted clock before sharing the service with actors.
    /// Durable timestamp normalization remains enforced by the store.
    pub fn with_clock(mut self, clock: Arc<dyn CoordinatorClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Borrows trusted service settings, including the receipt retention bound
    /// that an embedding transport must advertise to its callers.
    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    /// Enables native workflow observations against this runtime's own store.
    /// Each invocation requires [`crate::InspectionPolicy::workflow_labels`]
    /// and the usual independent Inspector decisions. Without this opt-in,
    /// inspection nodes fail with `E_POLICY`. No worker or connection is opened.
    pub fn with_inspection_policy(mut self, policy: Arc<dyn crate::InspectionPolicy>) -> Self {
        self.inspection = Some(crate::Inspector::new(self.store.clone(), policy));
        self
    }

    /// Selects a trusted bounded MCP adapter without loading code from executable
    /// documents. Endpoints, credentials and replay policy remain host facts.
    pub fn with_mcp(mut self, adapter: Arc<dyn crate::mcp::McpAdapter>) -> Self {
        self.mcp = Some(adapter);
        self
    }

    /// Independently verifies authoritative envelope bytes, authorizes registration
    /// and producer evidence, and commits the exact immutable envelope plus detached
    /// provenance. Identical bytes are idempotent; equal fingerprint/different bytes
    /// is an integrity failure. Compiler analysis never substitutes for this check.
    ///
    /// # Errors
    /// Returns structural/profile/schema admission, policy, representation or storage
    /// failures. No authoritative graph/provenance is saved on verification/denial.
    pub async fn register_graph(
        &self,
        context: &HostContext,
        bytes: &[u8],
        attestations: &[Attestation],
    ) -> Result<GraphRegistration, RuntimeError> {
        let evidence = attestation_value(context, attestations, &self.config.limits)?;
        let admitted = Arc::new(verify_executable_owned(
            bytes,
            Arc::clone(&self.registry),
            &self.config.limits,
        )?);
        self.policy.authorize(
            context,
            Authorization::RegisterGraph {
                executable: &admitted,
                attestations,
            },
        )?;
        let result = GraphRegistration {
            fingerprint: admitted.fingerprint(),
            graph_id: admitted.document().fields().graph_id.clone(),
        };
        self.registrations()?
            .store_graph(&admitted, bytes, &evidence)
            .await?;
        if self.store.binding.is_none() {
            self.cache(admitted)?;
        } else if self.config.max_cached_executables > 0 {
            self.remember(admitted, Some(bytes.to_vec()))?;
        }
        Ok(result)
    }

    /// Authorizes graph inspection and loads/re-admits its saved envelope against
    /// actual linked native implementations. A cache entry is immutable admitted
    /// data, never serialized compiler proof. Current authorization is checked even
    /// on cache hits.
    ///
    /// # Errors
    /// Returns current policy denial, missing/corrupt registration, changed profile
    /// or complete independent admission failure.
    pub async fn executable(
        &self,
        context: &HostContext,
        fingerprint: Digest,
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        self.policy
            .authorize(context, Authorization::InspectGraph { fingerprint })?;
        self.registered(fingerprint).await
    }

    pub(crate) async fn registered(
        &self,
        fingerprint: Digest,
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        if self.store.binding.is_none() {
            return self.admitted(fingerprint).await;
        }
        let bytes = self
            .registrations()?
            .graph_bytes(fingerprint)
            .await
            .map_err(graph_error)?;
        self.verify_registration(fingerprint, &bytes)
    }

    fn verify_registration(
        &self,
        fingerprint: Digest,
        bytes: &[u8],
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        {
            let cache = self.cache.lock().map_err(RuntimeError::invariant)?;
            if let Some(entry) = cache.get(&fingerprint)
                && entry.awaiting_pin.as_deref() == Some(bytes)
            {
                return Ok(entry.graph.clone());
            }
        }
        self.verify_graph(fingerprint, bytes)
    }

    pub(crate) async fn pin_start(
        &self,
        fingerprint: Digest,
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        // A new start still has to commit its management assignment. An
        // extension has no such step, so it always calls pin directly.
        self.registrations()?;
        if let Some(graph) = self.cached(fingerprint)? {
            return Ok(graph);
        }
        self.pin(fingerprint).await
    }

    pub(crate) async fn pin(
        &self,
        fingerprint: Digest,
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        let registry = self.registrations()?;
        if self.store.binding.is_none() {
            return self.admitted(fingerprint).await;
        }
        let bytes = registry
            .graph_bytes(fingerprint)
            .await
            .map_err(graph_error)?;
        let graph = self.verify_registration(fingerprint, &bytes)?;
        let checked = (self.config.max_cached_executables > 0)
            .then(|| ReconstructionEntry::new(self, &graph, &bytes));
        self.store
            .pin_graph(
                fingerprint,
                graph.document().fields().graph_id.clone(),
                bytes,
            )
            .await?;
        self.cache(graph.clone())?;
        if let Some(checked) = checked {
            self.store.documents.1.remember(checked);
        }
        Ok(graph)
    }

    fn cached(
        &self,
        fingerprint: Digest,
    ) -> Result<Option<Arc<VerifiedExecutable<'static>>>, RuntimeError> {
        Ok(self
            .cache
            .lock()
            .map_err(RuntimeError::invariant)?
            .get(&fingerprint)
            .filter(|entry| entry.awaiting_pin.is_none())
            .map(|entry| entry.graph.clone()))
    }

    // Only used for evidence reconstruction. The reader must fetch its own
    // local pin before borrowing a verified graph. Never install a borrowed
    // entry in the execution cache or use it to admit or restart work.
    pub(crate) async fn for_reconstruction(
        &self,
        fingerprint: Digest,
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        if let Some(cached) = self.cached(fingerprint)? {
            return Ok(cached);
        }
        let bytes = self
            .store
            .graph_bytes(fingerprint)
            .await
            .map_err(graph_error)?;
        if self.config.max_cached_executables > 0
            && let Some(graph) = self.store.documents.1.matching(self, fingerprint, &bytes)
        {
            return Ok(graph);
        }
        let admitted = self.verify_graph(fingerprint, &bytes)?;
        self.cache(Arc::clone(&admitted))?;
        Ok(admitted)
    }

    pub(crate) async fn admitted(
        &self,
        fingerprint: Digest,
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        if let Some(cached) = self.cached(fingerprint)? {
            return Ok(cached);
        }
        let bytes = self
            .store
            .graph_bytes(fingerprint)
            .await
            .map_err(graph_error)?;
        let admitted = self.verify_graph(fingerprint, &bytes)?;
        self.cache(Arc::clone(&admitted))?;
        Ok(admitted)
    }

    fn verify_graph(
        &self,
        fingerprint: Digest,
        bytes: &[u8],
    ) -> Result<Arc<VerifiedExecutable<'static>>, RuntimeError> {
        let admitted = Arc::new(verify_executable_owned(
            bytes,
            Arc::clone(&self.registry),
            &self.config.limits,
        )?);
        if admitted.fingerprint() != fingerprint {
            return Err(RuntimeError::failure(FailureCode::Digest));
        }
        Ok(admitted)
    }

    /// Authorizes accepted artifact metadata before loading its immutable bytes,
    /// then checks raw content and original typed/provenance identities. A staged
    /// blob without committed metadata is not readable through this API.
    ///
    /// # Errors
    /// Returns missing/retained data, current policy denial or integrity failures.
    pub async fn read_artifact(
        &self,
        context: &HostContext,
        id: ArtifactId,
    ) -> Result<AuthorizedValue, RuntimeError> {
        self.artifact_reader().read(context, id).await
    }

    pub(crate) fn artifact_reader(&self) -> crate::artifact::access::ArtifactReader {
        crate::artifact::access::ArtifactReader::new(
            self.store.clone(),
            Arc::clone(&self.policy),
            self.config.limits.clone(),
        )
    }

    fn cache(&self, executable: Arc<VerifiedExecutable<'static>>) -> Result<(), RuntimeError> {
        self.remember(executable, None)
    }

    fn remember(
        &self,
        executable: Arc<VerifiedExecutable<'static>>,
        awaiting_pin: Option<Vec<u8>>,
    ) -> Result<(), RuntimeError> {
        if self.config.max_cached_executables == 0 {
            return Ok(());
        }
        let mut cache = self.cache.lock().map_err(RuntimeError::invariant)?;
        if !cache.contains_key(&executable.fingerprint())
            && cache.len() >= self.config.max_cached_executables
        {
            cache.pop_first();
        }
        if awaiting_pin.is_some()
            && cache
                .get(&executable.fingerprint())
                .is_some_and(|e| e.awaiting_pin.is_none())
        {
            return Ok(());
        }
        cache.insert(
            executable.fingerprint(),
            CachedExecutable {
                graph: executable,
                awaiting_pin,
            },
        );
        Ok(())
    }

    fn missing_graph() -> RuntimeError {
        RuntimeError::failure(FailureCode::Executable)
    }
}

fn graph_error(error: StoreError) -> RuntimeError {
    if error == StoreError::Missing {
        Runtime::missing_graph()
    } else {
        error.into()
    }
}

fn attestation_value(
    context: &HostContext,
    attestations: &[Attestation],
    limits: &Limits,
) -> Result<Value, RuntimeError> {
    let mut accounting = RecordAccounting::new(limits)?;
    accounting
        .collection(2, 0)
        .map_err(RuntimeError::invalid_input)?;
    accounting
        .text(context.principal(), 1)
        .map_err(RuntimeError::invalid_input)?;
    accounting
        .collection(attestations.len(), 1)
        .map_err(RuntimeError::invalid_input)?;
    let mut values = Vec::new();
    for attestation in attestations {
        if attestation.evidence.len() > limits.max_document_bytes
            || attestation.format.len() > limits.max_document_bytes
        {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let value = Value::Map(Map::try_from_entries([
            ("format".into(), Value::Text(attestation.format.clone())),
            (
                "evidence".into(),
                Value::Bytes(attestation.evidence.clone()),
            ),
        ])?);
        accounting
            .value(&value, 2)
            .map_err(RuntimeError::invalid_input)?;
        values.push(value);
    }
    Ok(Value::Array(vec![
        Value::Text(context.principal().into()),
        Value::Array(values),
    ]))
}

/// Runtime boundary failure with stable public classification and structured
/// redacted stage causes. No submitted executable or value bytes are retained.
#[derive(Debug)]
#[non_exhaustive]
pub enum RuntimeError {
    /// Complete native admission failed.
    Verification(Box<ExecutableVerificationError>),
    /// Trusted storage operation failed.
    Storage(StoreError),
    /// Stable policy/execution/ingress failure.
    Failure(RuntimeFailure),
    /// Runtime record representation failed.
    Record(RuntimeRecordError),
    /// Proposed or stored artifact failed value/metadata integrity checks.
    Artifact(Box<ArtifactError>),
    /// Protected tool normalization processing failed independently of contract mismatch.
    ToolNormalization(Box<crate::ToolNormalizationError>),
    /// Authorized passive inference failed without dispatching or producing a revision.
    Inference(Box<htlk_analyzer::InferenceError>),
}

impl RuntimeError {
    // A decoding error has different authority depending on where its bytes
    // came from. Classify at the call site without retaining the source data.
    pub(crate) fn invalid_input<E>(_: E) -> Self {
        Self::failure(FailureCode::Input)
    }

    pub(crate) fn corrupt<E>(_: E) -> Self {
        Self::failure(FailureCode::Digest)
    }

    pub(crate) fn invariant<E>(_: E) -> Self {
        Self::failure(FailureCode::Invariant)
    }

    pub(crate) fn failure(code: FailureCode) -> Self {
        Self::Failure(RuntimeFailure::new(code))
    }

    /// Stable error classification, independent of backend text.
    pub fn code(&self) -> FailureCode {
        match self {
            Self::Failure(f) => f.code(),
            Self::Storage(e) => e.code(),
            Self::Record(RuntimeRecordError::Integrity) => FailureCode::Digest,
            Self::Record(_) => FailureCode::Input,
            Self::Artifact(error) => error.code(FailureBoundary::Input),
            Self::ToolNormalization(error) => error.code(),
            Self::Inference(e) => inference_code(e),
            Self::Verification(e) => verification_code(e),
        }
    }
}

fn inference_code(error: &htlk_analyzer::InferenceError) -> FailureCode {
    match error {
        htlk_analyzer::InferenceError::Limit { .. }
        | htlk_analyzer::InferenceError::AllocationFailed => FailureCode::Budget,
        htlk_analyzer::InferenceError::Json(
            htlk_executable::JsonError::LimitExceeded { .. }
            | htlk_executable::JsonError::AllocationFailed,
        ) => FailureCode::Budget,
        _ => FailureCode::Input,
    }
}

fn verification_code(error: &ExecutableVerificationError) -> FailureCode {
    match error {
        ExecutableVerificationError::Envelope(
            htlk_executable::EnvelopeError::FingerprintMismatch,
        ) => FailureCode::Digest,
        ExecutableVerificationError::Document(error)
            if matches!(
                error.as_ref(),
                htlk_executable::DocumentError::DigestMismatch(_)
            ) =>
        {
            FailureCode::Digest
        },
        ExecutableVerificationError::Registry(_) | ExecutableVerificationError::Policy(_) => {
            FailureCode::Profile
        },
        _ => FailureCode::Executable,
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.code().message())
    }
}

impl std::error::Error for RuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Verification(e) => Some(e.as_ref()),
            Self::Storage(e) => Some(e),
            Self::Failure(e) => Some(e),
            Self::Record(e) => Some(e),
            Self::Artifact(e) => Some(e.as_ref()),
            Self::ToolNormalization(e) => Some(e.as_ref()),
            Self::Inference(e) => Some(e.as_ref()),
        }
    }
}

impl From<ExecutableVerificationError> for RuntimeError {
    fn from(e: ExecutableVerificationError) -> Self {
        Self::Verification(Box::new(e))
    }
}

impl From<StoreError> for RuntimeError {
    fn from(e: StoreError) -> Self {
        Self::Storage(e)
    }
}

impl From<RuntimeFailure> for RuntimeError {
    fn from(e: RuntimeFailure) -> Self {
        Self::Failure(e)
    }
}

impl From<RuntimeRecordError> for RuntimeError {
    fn from(e: RuntimeRecordError) -> Self {
        Self::Record(e)
    }
}

impl From<cbor::Error> for RuntimeError {
    fn from(e: cbor::Error) -> Self {
        Self::Record(RuntimeRecordError::Codec(e))
    }
}

impl From<ArtifactError> for RuntimeError {
    fn from(error: ArtifactError) -> Self {
        Self::Artifact(Box::new(error))
    }
}

impl From<crate::ToolNormalizationError> for RuntimeError {
    fn from(error: crate::ToolNormalizationError) -> Self {
        Self::ToolNormalization(Box::new(error))
    }
}

impl From<htlk_analyzer::InferenceError> for RuntimeError {
    fn from(error: htlk_analyzer::InferenceError) -> Self {
        Self::Inference(Box::new(error))
    }
}

// This hint may follow inspection handles, but never owns the resident graph,
// its native implementations, or the policy. Losing it is a cache miss.
#[derive(Clone, Default)]
pub(crate) struct Reconstruction(Arc<Mutex<Option<ReconstructionEntry>>>);

struct ReconstructionEntry {
    registry: std::sync::Weak<NativeRegistry>,
    graph: std::sync::Weak<VerifiedExecutable<'static>>,
    envelope: Digest,
    limits: Limits,
}

impl ReconstructionEntry {
    fn new(runtime: &Runtime, graph: &Arc<VerifiedExecutable<'static>>, bytes: &[u8]) -> Self {
        Self {
            registry: Arc::downgrade(&runtime.registry),
            graph: Arc::downgrade(graph),
            envelope: htlk_executable::digest::hash_bytes(bytes),
            limits: runtime.config.limits.clone(),
        }
    }
}

impl Reconstruction {
    fn remember(&self, entry: ReconstructionEntry) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(entry);
        }
    }

    fn matching(
        &self,
        runtime: &Runtime,
        fingerprint: Digest,
        bytes: &[u8],
    ) -> Option<Arc<VerifiedExecutable<'static>>> {
        let (graph, envelope) = {
            let guard = self.0.lock().ok()?;
            let entry = guard.as_ref()?;
            if !std::ptr::eq(entry.registry.as_ptr(), Arc::as_ptr(&runtime.registry))
                || entry.limits.max_depth != runtime.config.limits.max_depth
                || entry.limits.max_document_bytes != runtime.config.limits.max_document_bytes
            {
                return None;
            }
            (entry.graph.upgrade()?, entry.envelope)
        };
        (graph.fingerprint() == fingerprint
            && htlk_executable::digest::hash_bytes(bytes) == envelope)
            .then_some(graph)
    }
}
