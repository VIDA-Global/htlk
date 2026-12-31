//! Exact host-linked pure-library admission and checked dispatch.
#[cfg(test)]
mod conformance;
use crate::{
    CallbackInvocation, StandardLibrary, StandardLibraryCatalog, StandardLibrarySelection,
};
use crate::{
    CheckedExpression, EvaluationArgument, EvaluationContext, EvaluationError, EvaluationMeter,
    EvaluationOutcome, EvaluationResult, EvaluationValue, EvaluatorLimits, Expression,
    ExpressionCallType, ExpressionCallbackType, Identifier, Library, MetadataError, NativeSchemas,
    PathStep, PromptTemplate, ValueReference, digest::Digest,
};
use htlk_cbor::Limits;
use htlk_executable::cbor as htlk_cbor;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

/// A trusted pure native implementation. It must charge variable work through the
/// supplied meter before performing it and invoke callbacks through the supplied
/// context. Native Rust implementations are trusted code, not sandboxed programs.
pub type NativeFunctionImpl = for<'a, 'b> fn(
    &[EvaluationArgument],
    &NativeCallContext<'a>,
    &mut EvaluationMeter<'b>,
) -> Result<EvaluationValue, EvaluationError>;

/// One linked function with a mandatory deterministic dispatch charge.
#[derive(Clone, Copy)]
pub struct NativeFunction {
    implementation: NativeFunctionImpl,
    base_work: u64,
}

impl NativeFunction {
    /// Declares a trusted pure implementation and its positive base work charge.
    ///
    /// # Errors
    /// Returns an invalid-work error for zero base work.
    pub fn new(
        implementation: NativeFunctionImpl,
        base_work: u64,
    ) -> Result<Self, NativeRegistryError> {
        if base_work == 0 {
            return Err(NativeRegistryError::InvalidWork);
        }
        Ok(Self {
            implementation,
            base_work,
        })
    }
}

#[derive(Clone)]
struct LinkedLibrary {
    standard: bool,
    bytes: usize,
    manifest: Library,
    functions: BTreeMap<Identifier, NativeFunction>,
}

#[derive(Clone)]
struct StandardBindings {
    manifests: BTreeMap<StandardLibrary, Library>,
    libraries: BTreeMap<Digest, LinkedLibrary>,
}

impl StandardBindings {
    fn stage(
        selection: StandardLibrarySelection,
        limits: &Limits,
    ) -> Result<Self, NativeRegistryError> {
        // A host often uses separate codec limits for compiler and runtime.
        // Keep one bounded slot for each. No registry or policy is shared,
        // and a different limit pair always requires independent staging.
        type Slot = std::sync::OnceLock<((usize, usize), StandardBindings)>;
        static DEFAULT: Slot = Slot::new();
        static HOST: Slot = Slot::new();
        let &Limits {
            max_document_bytes,
            max_depth,
        } = limits;
        let default = Limits::default();
        let bounds = (max_document_bytes, max_depth);
        let slot = if bounds == (default.max_document_bytes, default.max_depth) {
            &DEFAULT
        } else {
            &HOST
        };
        let share = matches!(selection, StandardLibrarySelection::All);
        if share
            && let Some((cached, bindings)) = slot.get()
            && *cached == bounds
        {
            return Ok(bindings.clone());
        }
        let (catalog, staged) = StandardLibraryCatalog::stage(selection, limits)?;
        let bindings = Self {
            manifests: catalog.0,
            libraries: staged.libraries,
        };
        if share {
            let _ = slot.set((bounds, bindings.clone()));
        }
        Ok(bindings)
    }
}

/// Bounded host-owned registry. Unreferenced linked libraries are permitted;
/// every reached supplied manifest must match its complete linked manifest.
/// The empty registry supports the specified evaluator core without inventing a
/// standard-library inventory. Registration never runs library code.
pub struct NativeRegistry {
    libraries: BTreeMap<Digest, LinkedLibrary>,
    limits: Limits,
    bytes: usize,
    policies: BTreeSet<Digest>,
}

impl NativeRegistry {
    pub(crate) fn into_functions(
        mut self,
        id: Digest,
    ) -> Result<BTreeMap<Identifier, NativeFunction>, NativeRegistryError> {
        self.libraries
            .remove(&id)
            .map(|entry| entry.functions)
            .ok_or(NativeRegistryError::UnknownLibrary)
    }

    /// Creates an empty registry under validated host admission limits.
    ///
    /// # Errors
    /// Returns unsupported codec configuration.
    pub fn new(limits: &Limits) -> Result<Self, NativeRegistryError> {
        limits.validate()?;
        Ok(Self {
            libraries: BTreeMap::new(),
            limits: limits.clone(),
            bytes: 0,
            policies: BTreeSet::new(),
        })
    }

    /// Selects an exact host policy and returns its shipped native profile.
    /// Selection is idempotent and must come from trusted host configuration;
    /// untrusted executable policy contents do not select themselves.
    ///
    /// # Errors
    /// Returns invalid policy/profile metadata or registry admission limits.
    /// Failure leaves the registry unchanged.
    pub fn link_policy(
        &mut self,
        policy: &crate::PolicyDocument,
    ) -> Result<crate::ExecutionProfile, NativeRegistryError> {
        let profile = crate::native_profile(policy, &self.limits)?;
        if !self.policies.contains(&policy.digest()) {
            let bytes = self
                .bytes
                .checked_add(32)
                .ok_or(NativeRegistryError::Limit)?;
            if bytes > self.limits.max_document_bytes {
                return Err(NativeRegistryError::Limit);
            }
            self.policies.insert(policy.digest());
            self.bytes = bytes;
        }
        Ok(profile)
    }

    /// Links exactly the complete manifest's functions under its implementation
    /// identity. The host vouches for code identity, purity and metering; submitted
    /// executable metadata cannot register or replace implementations.
    ///
    /// # Errors
    /// Rejects duplicate identities, missing/extra functions, or admission limits.
    /// Failure leaves the registry unchanged.
    pub fn register(
        &mut self,
        manifest: Library,
        functions: BTreeMap<Identifier, NativeFunction>,
    ) -> Result<(), NativeRegistryError> {
        let encoded = manifest.encode(&self.limits)?;
        for (_, signature) in manifest.functions() {
            htlk_analyzer::check_function_signature(signature, &self.limits)?;
        }
        let id = manifest.implementation_digest();
        if self.libraries.contains_key(&id) {
            return Err(NativeRegistryError::DuplicateLibrary);
        }
        if functions.len() != manifest.functions().len()
            || !functions
                .keys()
                .zip(manifest.functions())
                .all(|(a, (b, _))| a == b)
        {
            return Err(NativeRegistryError::FunctionCoverage);
        }
        let bytes = self
            .bytes
            .checked_add(encoded.len())
            .ok_or(NativeRegistryError::Limit)?;
        if bytes > self.limits.max_document_bytes {
            return Err(NativeRegistryError::Limit);
        }
        self.libraries.insert(
            id,
            LinkedLibrary {
                standard: false,
                bytes: encoded.len(),
                manifest,
                functions,
            },
        );
        self.bytes = bytes;
        Ok(())
    }

    /// Atomically link the requested standard categories. Only registrations made
    /// through this API can satisfy a subsequent selection without reinstallation.
    ///
    /// # Errors
    /// Rejects invalid manifests, conflicting registrations and cumulative limits.
    pub fn link_standard(
        &mut self,
        selection: StandardLibrarySelection,
    ) -> Result<StandardLibraryCatalog, NativeRegistryError> {
        let staged = StandardBindings::stage(selection, &self.limits)?;
        let mut additions = BTreeMap::new();
        let mut bytes = self.bytes;
        for (id, mut incoming) in staged.libraries {
            if let Some(current) = self.libraries.get(&id) {
                if !current.standard || current.manifest != incoming.manifest {
                    return Err(NativeRegistryError::DuplicateLibrary);
                }
                continue;
            }
            bytes = bytes
                .checked_add(incoming.bytes)
                .filter(|n| *n <= self.limits.max_document_bytes)
                .ok_or(NativeRegistryError::Limit)?;
            incoming.standard = true;
            additions.insert(id, incoming);
        }
        self.libraries.append(&mut additions);
        self.bytes = bytes;
        Ok(StandardLibraryCatalog(staged.manifests))
    }

    /// Link one category and return its compiler manifest.
    ///
    /// # Errors
    /// Propagates standard selection errors.
    pub fn link_standard_library(
        &mut self,
        category: StandardLibrary,
    ) -> Result<Library, NativeRegistryError> {
        self.link_standard_libraries([category])?
            .0
            .remove(&category)
            .ok_or(NativeRegistryError::UnknownLibrary)
    }

    /// Link a subset, ignoring repeated selections.
    ///
    /// # Errors
    /// Propagates standard selection errors.
    pub fn link_standard_libraries(
        &mut self,
        categories: impl IntoIterator<Item = StandardLibrary>,
    ) -> Result<StandardLibraryCatalog, NativeRegistryError> {
        self.link_standard(StandardLibrarySelection::Only(
            categories.into_iter().collect(),
        ))
    }

    /// Link every shipped standard category in a single transaction.
    ///
    /// # Errors
    /// Propagates standard selection errors.
    pub fn link_all_standard_libraries(
        &mut self,
    ) -> Result<StandardLibraryCatalog, NativeRegistryError> {
        self.link_standard(StandardLibrarySelection::All)
    }

    /// Checks complete library metadata, including unused public signatures.
    ///
    /// # Errors
    /// Rejects unknown implementation identities, changed manifests, or limits.
    pub fn verify_library(&self, manifest: &Library) -> Result<(), NativeRegistryError> {
        manifest.to_value(&self.limits)?;
        let linked = self
            .libraries
            .get(&manifest.implementation_digest())
            .ok_or(NativeRegistryError::UnknownLibrary)?;
        if linked.manifest != *manifest {
            return Err(NativeRegistryError::ManifestMismatch);
        }
        Ok(())
    }

    /// Borrows the host-linked complete manifest for an exact implementation.
    pub fn library(&self, identity: &Digest) -> Option<&Library> {
        self.libraries.get(identity).map(|l| &l.manifest)
    }

    /// Verifies the exact shipped native engine profile and policy identity.
    /// The native JSON Schema backend retains its documented capability contract:
    /// no whole-validation fuel counter, hard heap cap, or in-process deadline.
    ///
    /// # Errors
    /// Rejects engine/core/policy identity mismatches or policy/metadata limits.
    pub fn verify_profile(
        &self,
        profile: &crate::ExecutionProfile,
        policy: &crate::PolicyDocument,
    ) -> Result<(), NativeRegistryError> {
        profile.to_value(&self.limits)?;
        let expected = crate::native_profile(policy, &self.limits)?;

        check_profile(profile, &expected)?;
        if !self.policies.contains(&policy.digest()) {
            return Err(NativeRegistryError::PolicyNotLinked);
        }
        Ok(())
    }

    /// Evaluates through exact linked native implementations. Frozen data/outcomes
    /// come from `frame`; library dispatch always uses this registry. Every supplied
    /// expression-environment library is checked before any branch executes.
    ///
    /// # Errors
    /// Returns manifest mismatch, execution/type/callback errors, or limits.
    pub fn evaluate(
        &self,
        expression: &CheckedExpression<'_>,
        frame: &impl EvaluationContext,
        schemas: Option<&NativeSchemas>,
        policy: &EvaluatorLimits,
    ) -> Result<EvaluationResult, EvaluationError> {
        let schemas = expression.schemas.or(schemas);
        for manifest in expression.environment.libraries.values() {
            self.verify_library(manifest)?;
        }
        self.evaluate_admitted(expression, frame, schemas, policy)
    }

    pub(crate) fn evaluate_admitted(
        &self,
        expression: &CheckedExpression<'_>,
        frame: &impl EvaluationContext,
        schemas: Option<&NativeSchemas>,
        policy: &EvaluatorLimits,
    ) -> Result<EvaluationResult, EvaluationError> {
        expression.evaluate(
            &RegistryContext {
                registry: self,
                frame,
                schemas,
            },
            schemas,
            policy,
        )
    }

    fn function(
        &self,
        library: Digest,
        name: &Identifier,
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<NativeFunction, EvaluationError> {
        let levels = (usize::BITS - self.libraries.len().leading_zeros()).max(1);
        meter.charge(32 * u64::from(levels))?;
        let library = self
            .libraries
            .get(&library)
            .ok_or(EvaluationError::UnknownFunction)?;
        let levels = (usize::BITS - library.functions.len().leading_zeros()).max(1);
        meter.charge((name.as_str().len() as u64).saturating_mul(u64::from(levels)))?;
        let function = *library
            .functions
            .get(name)
            .ok_or(EvaluationError::UnknownFunction)?;
        meter.charge(function.base_work)?;
        Ok(function)
    }
}

/// Callback capabilities for one admitted native call. Native functions cannot
/// replace the frozen data context or redirect dispatch through this interface.
pub struct NativeCallContext<'a> {
    invocation: NativeInvocation<'a>,
    context: &'a dyn EvaluationContext,
    schemas: Option<&'a NativeSchemas>,
}

enum NativeInvocation<'a> {
    Call(&'a ExpressionCallType),
    Callback {
        parameters: &'a [crate::Port],
        returns: &'a crate::Port,
        expression_path: &'a [usize],
    },
}

impl NativeCallContext<'_> {
    pub(crate) fn admitted_schemas(&self) -> Result<&NativeSchemas, EvaluationError> {
        self.schemas.ok_or(EvaluationError::UnresolvedType)
    }

    /// Concrete positional types/presence after rank-one generic inference.
    pub fn parameters(&self) -> &[crate::Port] {
        self.signature().0
    }

    /// Concrete result type/presence, including inference from the caller's result
    /// annotation for functions with no value arguments.
    pub fn returns(&self) -> &crate::Port {
        self.signature().1
    }

    /// Canonical origin of this admitted call or static callback reference.
    pub fn expression_path(&self) -> &[usize] {
        match &self.invocation {
            NativeInvocation::Call(boundary) => &boundary.expression_path,
            NativeInvocation::Callback { expression_path, .. } => expression_path,
        }
    }

    fn signature(&self) -> (&[crate::Port], &crate::Port) {
        match &self.invocation {
            NativeInvocation::Call(boundary) => (&boundary.parameters, &boundary.returns),
            NativeInvocation::Callback { parameters, returns, .. } => (parameters, returns),
        }
    }

    fn boundary(&self) -> Result<&ExpressionCallType, EvaluationError> {
        match self.invocation {
            NativeInvocation::Call(boundary) => Ok(boundary),
            NativeInvocation::Callback { .. } => Err(EvaluationError::UnresolvedType),
        }
    }

    /// Forwards ordinary values and statically admitted callback slots to a
    /// higher-order callback, retaining checked dispatch for further invocations.
    ///
    /// # Errors
    /// Returns incompatible callback/value boundaries, unknown slots, or limits.
    pub fn invoke_callback_with(
        &self,
        index: usize,
        arguments: &[crate::CallbackArgument<'_>],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<EvaluationValue, EvaluationError> {
        self.boundary()?
            .invoke_callback_with(index, arguments, self.context, self.schemas, meter)
    }

    /// Invokes the statically admitted callback at the given argument position.
    ///
    /// # Errors
    /// Returns invalid callback/value boundaries or shared evaluator limits.
    pub fn invoke_callback(
        &self,
        index: usize,
        arguments: &[EvaluationValue],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<EvaluationValue, EvaluationError> {
        self.boundary()?
            .invoke_callback(index, arguments, self.context, self.schemas, meter)
    }
}

struct RegistryContext<'a, C> {
    registry: &'a NativeRegistry,
    frame: &'a C,
    schemas: Option<&'a NativeSchemas>,
}

impl<C: EvaluationContext> EvaluationContext for RegistryContext<'_, C> {
    fn standard_category(&self, digest: Digest) -> Option<&str> {
        let library = self.registry.libraries.get(&digest)?;
        library.standard.then(|| library.manifest.library_id())
    }

    fn resolve(
        &self,
        reference: &ValueReference,
        path: &[PathStep],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<EvaluationValue, EvaluationError> {
        self.frame.resolve(reference, path, meter)
    }

    fn outcome(&self, node: &Identifier) -> Option<&EvaluationOutcome> {
        self.frame.outcome(node)
    }

    fn template(&self, digest: &Digest) -> Option<&PromptTemplate> {
        self.frame.template(digest)
    }

    fn call_typed(
        &self,
        _: &Expression,
        boundary: &ExpressionCallType,
        arguments: &[EvaluationArgument],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<EvaluationValue, EvaluationError> {
        let function = self
            .registry
            .function(boundary.library, &boundary.name, meter)?;
        (function.implementation)(
            arguments,
            &NativeCallContext {
                invocation: NativeInvocation::Call(boundary),
                context: self,
                schemas: self.schemas,
            },
            meter,
        )
    }

    fn call_callback(
        &self,
        callback: &ExpressionCallbackType,
        arguments: &[EvaluationArgument],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<EvaluationValue, EvaluationError> {
        let crate::ValueTypeKind::Function { parameters, returns } = callback.signature.kind()
        else {
            return Err(EvaluationError::UnresolvedType);
        };
        let function = self
            .registry
            .function(callback.library, &callback.name, meter)?;
        (function.implementation)(
            arguments,
            &NativeCallContext {
                invocation: NativeInvocation::Callback {
                    parameters,
                    returns,
                    expression_path: &callback.expression_path,
                },
                context: self,
                schemas: self.schemas,
            },
            meter,
        )
    }

    fn call_callback_typed(
        &self,
        callback: &ExpressionCallbackType,
        boundary: &ExpressionCallType,
        arguments: &[EvaluationArgument],
        meter: &mut EvaluationMeter<'_>,
    ) -> Result<EvaluationValue, EvaluationError> {
        let function = self
            .registry
            .function(callback.library, &callback.name, meter)?;
        (function.implementation)(
            arguments,
            &NativeCallContext {
                invocation: NativeInvocation::Call(boundary),
                context: self,
                schemas: self.schemas,
            },
            meter,
        )
    }
}

/// Redacted linked-registry admission failure.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NativeRegistryError {
    /// The exact policy was not selected by the trusted host registry.
    PolicyNotLinked,
    /// Profile differs from the shipped native implementation or policy.
    ProfileMismatch(&'static str),
    /// Invalid or oversized policy document.
    Policy(crate::PolicyError),
    /// Codec configuration or bounds.
    Codec(htlk_cbor::Error),
    /// Invalid or oversized manifest.
    Metadata(MetadataError),
    /// A dispatch charge must be positive.
    InvalidWork,
    /// An implementation identity is already registered.
    DuplicateLibrary,
    /// Function implementations do not exactly cover the manifest.
    FunctionCoverage,
    /// Aggregate registration bounds exceeded.
    Limit,
    /// Submitted identity is not linked.
    UnknownLibrary,
    /// Complete submitted manifest differs from the linked manifest.
    ManifestMismatch,
}

impl From<htlk_cbor::Error> for NativeRegistryError {
    fn from(e: htlk_cbor::Error) -> Self {
        Self::Codec(e)
    }
}

impl From<MetadataError> for NativeRegistryError {
    fn from(e: MetadataError) -> Self {
        Self::Metadata(e)
    }
}

impl From<crate::PolicyError> for NativeRegistryError {
    fn from(e: crate::PolicyError) -> Self {
        Self::Policy(e)
    }
}

impl fmt::Display for NativeRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native registry: {self:?}")
    }
}

impl std::error::Error for NativeRegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Codec(e) => Some(e),
            Self::Metadata(e) => Some(e),
            Self::Policy(e) => Some(e),
            _ => None,
        }
    }
}

fn check_profile(
    profile: &crate::ExecutionProfile,
    expected: &crate::ExecutionProfile,
) -> Result<(), NativeRegistryError> {
    if profile.core_digest() != expected.core_digest() {
        return Err(NativeRegistryError::ProfileMismatch("core"));
    }
    if profile.regex_engine() != expected.regex_engine() {
        return Err(NativeRegistryError::ProfileMismatch("regex"));
    }
    if profile.schema_validator() != expected.schema_validator() {
        return Err(NativeRegistryError::ProfileMismatch("schema"));
    }
    if profile.uri_template_engine() != expected.uri_template_engine() {
        return Err(NativeRegistryError::ProfileMismatch("uri_template"));
    }
    if profile.policy_document() != expected.policy_document() {
        return Err(NativeRegistryError::ProfileMismatch("policy"));
    }
    Ok(())
}
