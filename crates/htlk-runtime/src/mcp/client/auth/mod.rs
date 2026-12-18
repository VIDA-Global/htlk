//! Bounded MCP HTTP OAuth authorization-code/PKCE implementation.
//!
//! The host supplies CSPRNG entropy, presents the authorization URL, receives the
//! callback, and persists returned secrets. This module performs discovery, request
//! construction, callback validation, code exchange, and refresh. It never navigates
//! automatically or retries an MCP operation. In particular, acquiring a token is
//! not evidence that replaying an interrupted effectful POST is safe.
//!
//! This profile supports pre-registered public clients (`none`) and confidential
//! clients (`client_secret_basic` / `client_secret_post`). Dynamic registration,
//! Client ID Metadata Documents, ID-token authentication, and independently
//! versioned MCP authorization extensions are deliberately not implemented. OIDC
//! discovery is supported as an OAuth metadata source, not as a login protocol.
//! Stdio peers continue to obtain credentials through host environment configuration.
//!
//! Pre-registration provides a pinned issuer and an already registered exact
//! redirect. CIMD is deferred because publishing and maintaining a conforming
//! HTTPS client document is a separate host capability and draft-version contract.
//! Optional dynamic registration is deferred because it creates remote client
//! records and requires host registration/secret-lifecycle policy. Neither is
//! silently substituted for missing pre-registration or advertised as supported.

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use htlk_executable::{
    JsonDocument, ServerIdentity,
    cbor::{Limits, Map, Value},
};
use reqwest::{
    Client, Method, StatusCode, Url,
    header::{HeaderMap, HeaderValue},
};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

/// Redacted, stable failure categories. Remote response bodies, URLs, codes,
/// states, client secrets, and tokens never appear in errors or their sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OAuthError {
    /// Invalid local registration, binding, entropy shape, or limits.
    Configuration,
    /// Endpoint was not allowed by both URL security and host trust policy.
    UntrustedEndpoint,
    /// Malformed, ambiguous, or unsupported bearer challenge.
    Challenge,
    /// Invalid, mismatched, or unsupported discovery metadata.
    Metadata,
    /// No supported discovery document was found.
    DiscoveryUnavailable,
    /// Request count, byte, challenge, or time budget exhausted.
    Limit,
    /// Transport failure, including an interrupted token exchange. No retry occurs.
    Transport,
    /// Redirect responses are never followed by the protocol client.
    Redirect,
    /// Callback does not match the registered redirect, state, issuer, or resource.
    Callback,
    /// User or authorization server rejected authorization.
    Denied,
    /// Token endpoint rejected the request; remote diagnostics remain private.
    TokenRejected,
    /// Refresh was rejected with invalid_grant; new host authorization is required.
    RefreshRejected,
    /// Invalid or unsupported token response.
    Token,
    /// Credentials do not belong to the exact requested binding/client/issuer.
    Binding,
    /// Access token has expired or no expiry was supplied; refresh/authorize first.
    Expired,
}

impl fmt::Display for OAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MCP OAuth {self:?}")
    }
}

impl std::error::Error for OAuthError {}

/// Exact trusted scope for a credential. `server` is the host's compound server
/// identity and `principal` is its authenticated principal, not peer-provided text.
#[derive(Clone, PartialEq, Eq)]
pub struct CredentialBinding {
    server: String,
    principal: String,
    resource: Url,
}

impl CredentialBinding {
    /// Derives the server key from the exact compound identity using the same
    /// canonical digest as native sessions. Principal comes from trusted ownership.
    pub fn for_server(
        server: &ServerIdentity,
        principal: String,
        resource: Url,
        limits: &Limits,
    ) -> Result<Self, OAuthError> {
        let server = server
            .digest(limits)
            .map_err(|_| OAuthError::Configuration)?
            .to_string();
        Self::new(server, principal, resource)
    }

    /// Constructs a bounded exact scope. Resource URLs must not contain userinfo,
    /// fragments, or query parameters. No parent-path audience widening is inferred.
    pub fn new(server: String, principal: String, resource: Url) -> Result<Self, OAuthError> {
        Self::with_identity_bytes(server, principal, resource, 4096)
    }

    /// Constructs an exact scope with a byte ceiling per identity.
    pub fn with_identity_bytes(
        server: String,
        principal: String,
        resource: Url,
        maximum: usize,
    ) -> Result<Self, OAuthError> {
        if server.is_empty()
            || principal.is_empty()
            || server.len() > maximum
            || principal.len() > maximum
            || !http_url(&resource)
            || resource.query().is_some()
        {
            return Err(OAuthError::Configuration);
        }
        Ok(Self {
            server,
            principal,
            resource,
        })
    }

    /// Exact host server identity.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// Exact host-authenticated principal.
    pub fn principal(&self) -> &str {
        &self.principal
    }

    /// Exact protected resource indicator and credential destination.
    pub fn resource(&self) -> &Url {
        &self.resource
    }
}

impl fmt::Debug for CredentialBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CredentialBinding([redacted])")
    }
}

/// Trust roles are separate: trusting an MCP resource does not authorize fetching
/// arbitrary metadata URLs or sending client secrets to advertised token endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OAuthEndpointKind {
    /// Protected-resource metadata, including header-provided URLs.
    ResourceMetadata,
    /// OAuth/OIDC issuer discovery document.
    AuthorizationServerMetadata,
    /// URL handed to the host for explicit browser navigation.
    Authorization,
    /// Destination of authorization codes, verifiers, and client/refresh secrets.
    Token,
}

/// Trusted host network policy. Called before each request or navigation URL is
/// produced. Implementations must authorize the complete URL for its role and
/// binding; DNS/egress restrictions belong to the host's network environment.
pub trait OAuthEndpointPolicy: Send + Sync {
    /// Whether this specific URL may be used in this role for this binding.
    fn allows(&self, binding: &CredentialBinding, kind: OAuthEndpointKind, url: &Url) -> bool;
}

/// Finite bounds for a discovery/exchange/refresh operation. Host interaction time
/// is separately bounded by `authorization_lifetime`, not by the network timeout.
#[derive(Clone, Debug)]
pub struct OAuthLimits {
    /// Maximum bytes per JSON document, callback, or challenge header collection.
    pub bytes: usize,
    /// Total network time per public operation, including body reads and fallbacks.
    pub timeout: Duration,
    /// Maximum discovery requests, cumulative across resource and AS fallbacks.
    pub discovery_requests: usize,
    /// Maximum bearer challenges for one original MCP operation.
    pub challenges: usize,
    /// Maximum lifetime of a pending authorization (monotonic, process-local).
    pub authorization_lifetime: Duration,
    /// Explicit test/development exception, restricted to numeric loopback IPs.
    /// Host endpoint policy must still approve each HTTP URL.
    pub allow_http_loopback: bool,
}

/// Deployment bounds for OAuth discovery and authorization.
#[derive(Clone, Debug)]
pub struct OAuthCeilings {
    /// Deployment ceiling on document and header bytes.
    pub max_bytes: usize,
    /// Deployment ceiling on discovery requests.
    pub max_discovery_requests: usize,
    /// Maximum issuers examined in resource metadata.
    pub max_issuers: usize,
    /// Deployment ceiling on challenge count.
    pub max_challenges: usize,
    /// Deployment ceiling on network timeouts.
    pub max_timeout: Duration,
    /// Deployment ceiling on pending authorization lifetime.
    pub max_authorization_lifetime: Duration,
}

impl Default for OAuthCeilings {
    fn default() -> Self {
        Self {
            max_bytes: 1024 * 1024,
            max_discovery_requests: 16,
            max_issuers: 16,
            max_challenges: 8,
            max_timeout: Duration::from_secs(300),
            max_authorization_lifetime: Duration::from_secs(3600),
        }
    }
}

impl Default for OAuthLimits {
    fn default() -> Self {
        Self {
            bytes: 64 * 1024,
            timeout: Duration::from_secs(15),
            discovery_requests: 5,
            challenges: 2,
            authorization_lifetime: Duration::from_secs(600),
            allow_http_loopback: false,
        }
    }
}

impl OAuthLimits {
    pub(super) fn validate(&self) -> Result<(), OAuthError> {
        self.validate_with(&OAuthCeilings::default())
    }

    fn validate_with(&self, ceilings: &OAuthCeilings) -> Result<(), OAuthError> {
        let valid_time = |duration: Duration, maximum: Duration| {
            !duration.is_zero()
                && duration <= maximum
                && Instant::now().checked_add(duration).is_some()
        };
        if ceilings.max_issuers == 0
            || !(1..=ceilings.max_bytes).contains(&self.bytes)
            || !(1..=ceilings.max_discovery_requests).contains(&self.discovery_requests)
            || !(1..=ceilings.max_challenges).contains(&self.challenges)
            || !valid_time(self.timeout, ceilings.max_timeout)
            || !valid_time(
                self.authorization_lifetime,
                ceilings.max_authorization_lifetime,
            )
        {
            return Err(OAuthError::Configuration);
        }
        Ok(())
    }

    fn json(&self) -> Limits {
        Limits {
            max_document_bytes: self.bytes,
            ..Limits::default()
        }
    }
}

/// Host-provided pre-registration. Debug never reveals the client identifier or
/// secret. Client authentication is explicit rather than inferred from a secret.
pub struct OAuthRegistration {
    issuer: Url,
    client_id: String,
    redirect: Url,
    authentication: OAuthClientAuthentication,
}

/// Token endpoint client authentication for pre-registered clients.
pub enum OAuthClientAuthentication {
    /// Public client; PKCE remains mandatory.
    None,
    /// HTTP Basic with OAuth form-encoded identifier and secret.
    ClientSecretBasic(String),
    /// Secret sent in the token request body, only when advertised by metadata.
    ClientSecretPost(String),
}

impl fmt::Debug for OAuthClientAuthentication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::ClientSecretBasic(_) => "ClientSecretBasic([redacted])",
            Self::ClientSecretPost(_) => "ClientSecretPost([redacted])",
        })
    }
}

impl OAuthRegistration {
    /// Validates exact registered issuer and redirect. Redirects may use HTTPS or
    /// numeric loopback HTTP; callback query/fragment and issuer query are forbidden.
    pub fn new(
        issuer: Url,
        client_id: String,
        redirect: Url,
        authentication: OAuthClientAuthentication,
    ) -> Result<Self, OAuthError> {
        Self::with_credential_bytes(issuer, client_id, redirect, authentication, 4096)
    }

    /// Validates a registration with a byte ceiling per credential field.
    pub fn with_credential_bytes(
        issuer: Url,
        client_id: String,
        redirect: Url,
        authentication: OAuthClientAuthentication,
        maximum: usize,
    ) -> Result<Self, OAuthError> {
        Self::check_urls(&issuer, &redirect)?;
        let secret = match &authentication {
            OAuthClientAuthentication::None => None,
            OAuthClientAuthentication::ClientSecretBasic(s)
            | OAuthClientAuthentication::ClientSecretPost(s) => Some(s),
        };
        if client_id.is_empty()
            || client_id.len() > maximum
            || client_id.chars().any(char::is_control)
            || secret.is_some_and(|s| s.is_empty() || s.len() > maximum)
        {
            return Err(OAuthError::Configuration);
        }
        Ok(Self {
            issuer,
            client_id,
            redirect,
            authentication,
        })
    }

    fn check_urls(issuer: &Url, redirect: &Url) -> Result<(), OAuthError> {
        if !http_url(issuer)
            || issuer.query().is_some()
            || !http_url(redirect)
            || redirect.query().is_some()
            || !(redirect.scheme() == "https" || loopback(redirect))
        {
            return Err(OAuthError::Configuration);
        }
        Ok(())
    }

    fn auth_method(&self) -> &str {
        match self.authentication {
            OAuthClientAuthentication::None => "none",
            OAuthClientAuthentication::ClientSecretBasic(_) => "client_secret_basic",
            OAuthClientAuthentication::ClientSecretPost(_) => "client_secret_post",
        }
    }
}

impl fmt::Debug for OAuthRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthRegistration([redacted])")
    }
}

/// Parsed bearer challenge. Unknown diagnostics are discarded rather than logged.
#[derive(Clone)]
pub struct OAuthChallenge {
    metadata: Option<Url>,
    scopes: Option<Vec<String>>,
    insufficient_scope: bool,
}

/// Protected reason that native HTTP needs host authentication attention.
#[derive(Clone, Debug)]
pub enum McpAuthenticationReason {
    /// Credential acquisition failed before this HTTP request was sent.
    Credential(OAuthError),
    /// Acquisition was dropped by the caller/owner deadline or cancellation
    /// before this HTTP request was sent. No credential result was obtained.
    AcquisitionInterrupted,
    /// Resource returned 401/403. The parsed challenge may be absent for a
    /// non-OAuth 403; this never grants authority to replay an MCP operation.
    Challenge {
        /// HTTP status code, independent of JSON-RPC errors.
        status: u16,
        /// Bounded bearer challenge; remote diagnostic text is discarded.
        challenge: Option<OAuthChallenge>,
    },
    /// Resource returned a malformed, ambiguous, or over-budget challenge.
    InvalidChallenge {
        /// HTTP status code.
        status: u16,
        /// Redacted parser failure.
        error: OAuthError,
    },
}

/// Bounded process-local authentication concern. Contains protected host identity
/// and challenge data; consumers must authorize presentation/persistence. Debug
/// excludes identities, URLs and remote values. No concern retries an operation.
#[derive(Clone)]
pub struct McpAuthenticationConcern {
    /// Monotonic configuration-scoped sequence. Gaps mean overwritten concerns.
    pub sequence: u64,
    /// Exact trusted credential scope.
    pub binding: CredentialBinding,
    /// Process-local session epoch, including failed initialization attempts.
    pub epoch: u64,
    /// HTTP method that failed acquisition or received a challenge.
    pub method: Method,
    /// Client-origin RPC ID when this request belongs to an outgoing operation.
    pub request_id: Option<super::McpRequestId>,
    /// Structured local acquisition failure or HTTP challenge.
    pub reason: McpAuthenticationReason,
}

impl fmt::Debug for McpAuthenticationConcern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpAuthenticationConcern")
            .field("sequence", &self.sequence)
            .field("epoch", &self.epoch)
            .field("method", &self.method)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Latest-value authentication subscription. Slow consumers detect loss through
/// sequence gaps. The latest concern survives failed open/close and event overflow.
pub type McpAuthenticationConcerns =
    tokio::sync::watch::Receiver<Option<Arc<McpAuthenticationConcern>>>;

#[derive(Clone)]
pub(super) struct AuthenticationMonitor(
    tokio::sync::watch::Sender<Option<Arc<McpAuthenticationConcern>>>,
);

impl AuthenticationMonitor {
    pub fn new() -> Self {
        Self(tokio::sync::watch::channel(None).0)
    }

    pub fn subscribe(&self) -> McpAuthenticationConcerns {
        self.0.subscribe()
    }

    pub fn record(&self, mut concern: McpAuthenticationConcern) {
        self.0.send_modify(|latest| {
            concern.sequence = latest.as_ref().map_or(1, |c| c.sequence.saturating_add(1));
            *latest = Some(Arc::new(concern));
        });
    }
}

impl OAuthChallenge {
    /// Authoritative requested scopes, which need not be a subset of metadata.
    pub fn scopes(&self) -> Option<&[String]> {
        self.scopes.as_deref()
    }

    /// Whether the resource specifically requested a scope step-up.
    pub fn is_insufficient_scope(&self) -> bool {
        self.insufficient_scope
    }
}

impl fmt::Debug for OAuthChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthChallenge([redacted])")
    }
}

/// Per-original-operation challenge budget. Reuse it across refresh and scope
/// upgrades; do not reset it just because a new token was acquired. This type
/// grants no permission to retry or replay an MCP request.
#[derive(Debug)]
pub struct OAuthChallengeBudget {
    remaining: usize,
    seen: BTreeSet<[u8; 32]>,
}

impl OAuthChallengeBudget {
    /// Creates a finite budget from validated limits.
    pub fn new(limits: &OAuthLimits) -> Result<Self, OAuthError> {
        Self::with_ceilings(limits, &OAuthCeilings::default())
    }

    /// Checks the challenge budget against explicit host ceilings.
    pub fn with_ceilings(
        limits: &OAuthLimits,
        ceilings: &OAuthCeilings,
    ) -> Result<Self, OAuthError> {
        limits.validate_with(ceilings)?;
        Ok(Self {
            remaining: limits.challenges,
            seen: BTreeSet::new(),
        })
    }

    /// Consumes a challenge; repeated identical challenges fail immediately.
    pub fn admit(&mut self, challenge: &OAuthChallenge) -> Result<(), OAuthError> {
        let mut h = Sha256::new();
        h.update([u8::from(challenge.insufficient_scope)]);
        if let Some(url) = &challenge.metadata {
            h.update(url.as_str());
        }
        h.update([0]);
        if let Some(scopes) = &challenge.scopes {
            for scope in scopes {
                h.update(scope);
                h.update([0]);
            }
        }
        if self.remaining == 0 || !self.seen.insert(h.finalize().into()) {
            return Err(OAuthError::Limit);
        }
        self.remaining -= 1;
        Ok(())
    }
}

/// Validated discovery result, pinned to the exact binding and registration.
pub struct OAuthDiscovery {
    binding: CredentialBinding,
    issuer: Url,
    issuer_identifier: String,
    authorization: Url,
    token: Url,
    scopes: Option<Vec<String>>,
    refresh: bool,
    issuer_in_callback: bool,
    client_id: String,
}

impl OAuthDiscovery {
    /// Scopes selected from the challenge, otherwise protected-resource metadata.
    pub fn scopes(&self) -> Option<&[String]> {
        self.scopes.as_deref()
    }

    /// Exact trusted issuer, validated against both registration and AS metadata.
    pub fn issuer(&self) -> &Url {
        &self.issuer
    }
}

impl fmt::Debug for OAuthDiscovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthDiscovery([redacted])")
    }
}

/// Independent 256-bit random values supplied by the host's cryptographic RNG.
/// Never reuse either value, derive them from user input, or log them. Supplying
/// entropy explicitly keeps RNG/platform dependencies at the host boundary.
pub struct OAuthEntropy {
    state: [u8; 32],
    verifier: [u8; 32],
}

impl OAuthEntropy {
    /// Takes two independently generated CSPRNG outputs. Shape checks do not prove
    /// randomness; the host is responsible for their cryptographic generation.
    pub fn new(state: [u8; 32], verifier: [u8; 32]) -> Result<Self, OAuthError> {
        if state == verifier || state == [0; 32] || verifier == [0; 32] {
            return Err(OAuthError::Configuration);
        }
        Ok(Self { state, verifier })
    }
}

impl fmt::Debug for OAuthEntropy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthEntropy([redacted])")
    }
}

/// Single-use authorization transaction. No Clone/serialization: consuming it
/// prevents code-exchange replay, including after uncertain exchange delivery.
pub struct OAuthPendingAuthorization {
    discovery: OAuthDiscovery,
    url: Url,
    redirect: Url,
    state: String,
    verifier: String,
    expires: Instant,
}

impl OAuthPendingAuthorization {
    /// Protected URL for host-controlled consent/navigation. Do not log it.
    pub fn authorization_url(&self) -> &Url {
        &self.url
    }
}

impl fmt::Debug for OAuthPendingAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthPendingAuthorization([redacted])")
    }
}

/// Validated, resource/principal/registration-bound token secrets. The host may
/// persist explicit secret accessors in its own protected store. No automatic
/// persistence or Debug disclosure occurs, and refresh consumes this value.
pub struct OAuthTokens {
    binding: CredentialBinding,
    issuer: Url,
    client_id: String,
    access: String,
    refresh: Option<String>,
    scopes: Option<Vec<String>>,
    expires: Option<Instant>,
    expires_in: Option<Duration>,
}

impl OAuthTokens {
    /// Protected access-token secret, solely for host secret persistence.
    pub fn access_token(&self) -> &str {
        &self.access
    }

    /// Protected refresh-token secret, solely for host secret persistence.
    pub fn refresh_token(&self) -> Option<&str> {
        self.refresh.as_deref()
    }

    /// Granted scopes. Omitted scope inherits the request's scopes.
    pub fn scopes(&self) -> Option<&[String]> {
        self.scopes.as_deref()
    }

    /// AS-reported lifetime, measured conservatively from request dispatch.
    pub fn expires_in(&self) -> Option<Duration> {
        self.expires_in
    }

    /// Exact binding to use as part of the host persistence key.
    pub fn binding(&self) -> &CredentialBinding {
        &self.binding
    }

    /// Builds a sensitive Authorization header only for the exact binding and
    /// exact resource URL. No prefix/origin-only matching or token-in-URL occurs.
    /// Unknown expiry requires explicit refresh rather than indefinite token use.
    pub fn authorization(
        &self,
        binding: &CredentialBinding,
        destination: &Url,
    ) -> Result<OAuthAuthorization, OAuthError> {
        if binding != &self.binding || destination != self.binding.resource() {
            return Err(OAuthError::Binding);
        }
        if self.expires.is_none_or(|expires| Instant::now() >= expires) {
            return Err(OAuthError::Expired);
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {}", self.access))
            .map_err(|_| OAuthError::Token)?;
        value.set_sensitive(true);
        Ok(OAuthAuthorization(value))
    }
}

impl fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthTokens([redacted])")
    }
}

/// Sensitive header wrapper: Debug never prints the credential.
pub struct OAuthAuthorization(HeaderValue);

impl OAuthAuthorization {
    /// Applies the credential as an Authorization header. The transport must have
    /// disabled redirects and bound the request URL before calling its provider.
    pub fn apply(self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.header(reqwest::header::AUTHORIZATION, self.0)
    }
}

impl fmt::Debug for OAuthAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthAuthorization([redacted])")
    }
}

/// Async credential-provider result for native transport integration.
pub type OAuthCredentialFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<OAuthAuthorization>, OAuthError>> + Send + 'a>>;

/// Host-managed credential lookup/refresh boundary. Native HTTP must invoke this
/// on **every** POST (including responses/notifications), GET/resumption, and
/// DELETE. Implementations must verify exact server/resource/principal binding.
/// Acquisition does not authorize an MCP operation replay. The host owns storage,
/// navigation, refresh serialization, and its addressed authorization interaction.
pub trait McpCredentialProvider: Send + Sync {
    /// Returns current credentials, optionally refreshing before dispatch. `None`
    /// permits an unauthenticated first request to obtain a bearer challenge.
    fn authorization<'a>(
        &'a self,
        binding: &'a CredentialBinding,
        method: &'a Method,
        destination: &'a Url,
    ) -> OAuthCredentialFuture<'a>;
}

/// A validated token set is a read-only provider. Expiry fails explicitly; hosts
/// needing serialized refresh or persistence implement the same trait around
/// `OAuthClient` and their protected store.
impl McpCredentialProvider for OAuthTokens {
    fn authorization<'a>(
        &'a self,
        binding: &'a CredentialBinding,
        _method: &'a Method,
        destination: &'a Url,
    ) -> OAuthCredentialFuture<'a> {
        Box::pin(async move { OAuthTokens::authorization(self, binding, destination).map(Some) })
    }
}

/// OAuth mechanism with explicit host trust, pre-registration and network bounds.
/// No internal retry loop or secret cache is hidden behind this type.
pub struct OAuthClient {
    binding: CredentialBinding,
    registration: OAuthRegistration,
    policy: Arc<dyn OAuthEndpointPolicy>,
    limits: OAuthLimits,
    ceilings: OAuthCeilings,
    http: Client,
}

impl fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthClient([redacted])")
    }
}

impl OAuthClient {
    /// Creates a redirect-disabled, proxy-independent protocol client. Ambient
    /// proxy settings are not used for token/metadata requests. No I/O occurs.
    pub fn new(
        binding: CredentialBinding,
        registration: OAuthRegistration,
        policy: Arc<dyn OAuthEndpointPolicy>,
        limits: OAuthLimits,
    ) -> Result<Self, OAuthError> {
        Self::with_ceilings(
            binding,
            registration,
            policy,
            limits,
            OAuthCeilings::default(),
        )
    }

    /// Creates a client with explicit host ceilings for discovery and authorization.
    pub fn with_ceilings(
        binding: CredentialBinding,
        registration: OAuthRegistration,
        policy: Arc<dyn OAuthEndpointPolicy>,
        limits: OAuthLimits,
        ceilings: OAuthCeilings,
    ) -> Result<Self, OAuthError> {
        limits.validate_with(&ceilings)?;
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| OAuthError::Transport)?;
        let client = Self {
            binding,
            registration,
            policy,
            limits,
            ceilings,
            http,
        };
        client.secure(client.binding.resource())?;
        client.secure(&client.registration.issuer)?;
        Ok(client)
    }

    /// Rehydrates trusted host-persisted secrets for this exact binding and
    /// registration. The host must key its store by server, principal, resource,
    /// issuer and client ID, and compute remaining lifetime from a trusted clock.
    /// `None` lifetime permits refresh but never access-token dispatch. This API
    /// does not validate a token's signature/audience; those are the resource
    /// server's responsibility. Never import arbitrary peer-provided credentials.
    pub fn restore_tokens(
        &self,
        access: String,
        refresh: Option<String>,
        scopes: Option<Vec<String>>,
        remaining_lifetime: Option<Duration>,
    ) -> Result<OAuthTokens, OAuthError> {
        if !valid_access(&access)
            || access.len() > self.limits.bytes
            || refresh.as_ref().is_some_and(|s| {
                s.is_empty() || s.len() > self.limits.bytes || s.chars().any(char::is_control)
            })
        {
            return Err(OAuthError::Token);
        }
        let scopes = scopes.map(validate_scopes).transpose()?;
        let expires = remaining_lifetime
            .map(|d| Instant::now().checked_add(d).ok_or(OAuthError::Token))
            .transpose()?;
        Ok(OAuthTokens {
            binding: self.binding.clone(),
            issuer: self.registration.issuer.clone(),
            client_id: self.registration.client_id.clone(),
            access,
            refresh,
            scopes,
            expires,
            expires_in: remaining_lifetime,
        })
    }

    /// Builds an S256 authorization URL with exact redirect, resource and fresh
    /// state. The returned transaction must be kept private until its callback.
    pub fn begin_authorization(
        &self,
        discovery: OAuthDiscovery,
        entropy: OAuthEntropy,
    ) -> Result<OAuthPendingAuthorization, OAuthError> {
        self.check_discovery(&discovery)?;
        self.endpoint(OAuthEndpointKind::Authorization, &discovery.authorization)?;
        let state = URL_SAFE_NO_PAD.encode(entropy.state);
        let verifier = URL_SAFE_NO_PAD.encode(entropy.verifier);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = discovery.authorization.clone();
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &self.registration.client_id)
                .append_pair("redirect_uri", self.registration.redirect.as_str())
                .append_pair("state", &state)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("resource", self.binding.resource.as_str());
            if let Some(scopes) = &discovery.scopes
                && !scopes.is_empty()
            {
                query.append_pair("scope", &scopes.join(" "));
            }
        }
        if url.as_str().len() > self.limits.bytes {
            return Err(OAuthError::Limit);
        }
        self.endpoint(OAuthEndpointKind::Authorization, &url)?;
        Ok(OAuthPendingAuthorization {
            discovery,
            url,
            redirect: self.registration.redirect.clone(),
            state,
            verifier,
            expires: Instant::now() + self.limits.authorization_lifetime,
        })
    }

    /// Validates a host-received full callback URL, consumes the transaction, and
    /// exchanges its code exactly once. Bad/expired callbacks produce zero token
    /// requests. A lost exchange response requires explicit reconciliation/new
    /// authorization, never an automatic second code exchange.
    pub async fn finish_authorization(
        &self,
        pending: OAuthPendingAuthorization,
        callback: &Url,
    ) -> Result<OAuthTokens, OAuthError> {
        self.check_discovery(&pending.discovery)?;
        if pending.redirect != self.registration.redirect || Instant::now() >= pending.expires {
            return Err(OAuthError::Callback);
        }
        let code = self.callback(&pending, callback)?;
        let fields = vec![
            ("grant_type", "authorization_code".into()),
            ("code", code),
            ("redirect_uri", pending.redirect.to_string()),
            ("code_verifier", pending.verifier),
        ];
        self.token_request(&pending.discovery, fields, None).await
    }

    /// Refreshes once, consuming old tokens to discourage reuse after ambiguous
    /// delivery or rotation. A host that persisted the old refresh token must mark
    /// it unusable/uncertain before dispatch and atomically replace it afterward.
    /// Omitted refresh_token inherits the prior value; present values rotate it.
    pub async fn refresh(
        &self,
        discovery: &OAuthDiscovery,
        previous: OAuthTokens,
    ) -> Result<OAuthTokens, OAuthError> {
        self.check_discovery(discovery)?;
        if previous.binding != self.binding
            || previous.issuer != self.registration.issuer
            || previous.client_id != self.registration.client_id
        {
            return Err(OAuthError::Binding);
        }
        if !discovery.refresh {
            return Err(OAuthError::TokenRejected);
        }
        let refresh = previous.refresh.ok_or(OAuthError::RefreshRejected)?;
        let fields = vec![
            ("grant_type", "refresh_token".into()),
            ("refresh_token", refresh.clone()),
        ];
        self.token_request(discovery, fields, Some((refresh, previous.scopes)))
            .await
    }

    fn secure(&self, url: &Url) -> Result<(), OAuthError> {
        if !http_url(url)
            || url.as_str().len() > self.limits.bytes
            || !(url.scheme() == "https" || (self.limits.allow_http_loopback && loopback(url)))
        {
            return Err(OAuthError::UntrustedEndpoint);
        }
        Ok(())
    }

    fn endpoint(&self, kind: OAuthEndpointKind, url: &Url) -> Result<(), OAuthError> {
        self.secure(url)?;
        if !self.policy.allows(&self.binding, kind, url) {
            return Err(OAuthError::UntrustedEndpoint);
        }
        Ok(())
    }

    fn check_discovery(&self, d: &OAuthDiscovery) -> Result<(), OAuthError> {
        if d.binding != self.binding
            || d.issuer != self.registration.issuer
            || d.client_id != self.registration.client_id
        {
            return Err(OAuthError::Binding);
        }
        Ok(())
    }

    async fn first_document(
        &self,
        locations: Vec<Url>,
        kind: OAuthEndpointKind,
        deadline: Instant,
        remaining: &mut usize,
    ) -> Result<JsonDocument, OAuthError> {
        for url in locations {
            self.endpoint(kind, &url)?;
            if *remaining == 0 {
                return Err(OAuthError::Limit);
            }
            *remaining -= 1;
            let timeout = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(OAuthError::Limit)?;
            let response = self
                .http
                .get(url)
                .header("accept", "application/json")
                .timeout(timeout)
                .send()
                .await
                .map_err(network_error)?;
            if matches!(
                response.status(),
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ) {
                continue;
            }
            if response.status().is_redirection() {
                return Err(OAuthError::Redirect);
            }
            if response.status() != StatusCode::OK {
                return Err(OAuthError::Metadata);
            }
            return self.document(response).await;
        }
        Err(OAuthError::DiscoveryUnavailable)
    }

    async fn document(&self, mut response: reqwest::Response) -> Result<JsonDocument, OAuthError> {
        if response
            .content_length()
            .is_some_and(|n| n > self.limits.bytes as u64)
        {
            return Err(OAuthError::Limit);
        }
        let mime = response
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(str::trim);
        if !mime.is_some_and(|s| s.eq_ignore_ascii_case("application/json")) {
            return Err(OAuthError::Metadata);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if chunk.len() > self.limits.bytes.saturating_sub(bytes.len()) {
                return Err(OAuthError::Limit);
            }
            bytes.extend_from_slice(&chunk);
        }
        JsonDocument::new(&bytes, &self.limits.json()).map_err(|_| OAuthError::Metadata)
    }
}

fn network_error(error: reqwest::Error) -> OAuthError {
    if error.is_timeout() {
        OAuthError::Limit
    } else {
        OAuthError::Transport
    }
}

fn valid_access(access: &str) -> bool {
    let (content, padding) = access
        .find('=')
        .map_or((access, ""), |index| access.split_at(index));
    !content.is_empty()
        && content
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
        && padding.bytes().all(|b| b == b'=')
}

fn http_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    })
}

fn resource_locations(resource: &Url) -> Vec<Url> {
    let path = resource.path().trim_end_matches('/');
    let root = "/.well-known/oauth-protected-resource";
    let mut locations = vec![metadata_url(resource, &format!("{root}{path}"))];
    if !path.is_empty() {
        locations.push(metadata_url(resource, root));
    }
    locations
}

fn issuer_locations(issuer: &Url) -> Vec<Url> {
    let path = issuer.path().trim_end_matches('/');
    let openid = "/.well-known/openid-configuration";
    let mut locations = vec![
        metadata_url(
            issuer,
            &format!("/.well-known/oauth-authorization-server{path}"),
        ),
        metadata_url(issuer, &format!("{openid}{path}")),
    ];
    if !path.is_empty() {
        locations.push(metadata_url(issuer, &format!("{path}{openid}")));
    }
    locations
}

fn metadata_url(base: &Url, path: &str) -> Url {
    let mut location = base.clone();
    location.set_query(None);
    location.set_path(path);
    location
}

fn reserved_authorization(key: &str) -> bool {
    matches!(
        key,
        "response_type"
            | "client_id"
            | "redirect_uri"
            | "state"
            | "code_challenge"
            | "code_challenge_method"
            | "resource"
            | "scope"
    )
}

fn object(value: &Value, error: OAuthError) -> Result<&Map, OAuthError> {
    if let Value::Map(map) = value {
        Ok(map)
    } else {
        Err(error)
    }
}

fn text<'a>(map: &'a Map, key: &str, error: OAuthError) -> Result<&'a str, OAuthError> {
    optional_text(map, key, error)?.ok_or(error)
}

fn optional_text<'a>(
    map: &'a Map,
    key: &str,
    error: OAuthError,
) -> Result<Option<&'a str>, OAuthError> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::Text(s)) => Ok(Some(s)),
        _ => Err(error),
    }
}

fn strings(map: &Map, key: &str, error: OAuthError) -> Result<Option<Vec<String>>, OAuthError> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| match v {
                Value::Text(s) => Ok(s.clone()),
                _ => Err(error),
            })
            .collect::<Result<_, _>>()
            .map(Some),
        _ => Err(error),
    }
}

fn parse_scopes(value: &str, error: OAuthError) -> Result<Vec<String>, OAuthError> {
    if value.is_empty() {
        return Err(error);
    }
    validate_scopes(value.split(' ').map(str::to_owned).collect()).map_err(|_| error)
}

fn validate_scopes(scopes: Vec<String>) -> Result<Vec<String>, OAuthError> {
    if scopes.iter().any(|s| {
        s.is_empty()
            || !s
                .bytes()
                .all(|b| b == 0x21 || (0x23..=0x5b).contains(&b) || (0x5d..=0x7e).contains(&b))
    }) {
        return Err(OAuthError::Metadata);
    }
    let mut seen = BTreeSet::new();
    Ok(scopes
        .into_iter()
        .filter(|s| seen.insert(s.clone()))
        .collect())
}

fn form_component(value: &str) -> String {
    let mut url = Url::parse("https://form.invalid/").expect("constant URL");
    url.query_pairs_mut().append_pair("v", value);
    url.query().expect("query was set")[2..].to_owned()
}

mod challenge;
mod discovery;
mod exchange;
#[cfg(test)]
mod tests;
