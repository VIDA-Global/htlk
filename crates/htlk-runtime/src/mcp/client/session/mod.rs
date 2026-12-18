//! Long-lived transport ownership, independent of caller execution reactors.
use super::*;
use crate::mcp::{McpAttemptContext, McpDelivery, McpEndpoint, McpRequest};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
};

pub(super) mod wire;
use wire::Wire;
mod lifecycle;

#[derive(Clone)]
struct Supervisor {
    registry: Registry,
    config: Arc<McpClientConfig>,
    executors: workers::Executors,
    stop: Arc<McpCancellation>,
    epochs: Arc<AtomicU64>,
    dispatcher: mpsc::Sender<Command>,
}

struct Opening {
    owner: McpOwner,
    server: ServerIdentity,
    endpoint: McpEndpoint,
    limits: Limits,
    lifetime: Arc<McpCancellation>,
}

/// Correlated protocol result or protected protocol error, separate from local I/O
/// failure and conservative delivery evidence.
pub struct McpClientReply {
    /// Independent durable task acceptance registration, when this was a task
    /// creation. Failure never replaces correlated delivery or protected bytes.
    pub task_registration: Option<Result<(), RuntimeFailure>>,
    /// Exact correlated outgoing RPC identity, available for addressed error
    /// evidence inspection. Absent when no correlated response was admitted.
    pub request_id: Option<McpRequestId>,
    /// Whether sending/completion was actually observed.
    pub delivery: McpDelivery,
    /// Local transport/validation failure or complete correlated result/error.
    pub result: Result<Result<JsonDocument, McpRpcError>, RuntimeFailure>,
    /// Exact result-object bytes before JSON normalization; protocol errors retain
    /// their own original bytes in `McpRpcError`. Absent for local failures.
    pub raw_result: Option<Vec<u8>>,
    /// Independent URL-required admission outcome. A failure here never replaces
    /// the original correlated RPC error or changes its delivery classification.
    pub url_interactions: Option<Result<Vec<Digest>, RuntimeFailure>>,
    // Holds response capacity until the caller consumes or drops this reply.
    _reservation: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl fmt::Debug for McpClientReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpClientReply")
            .field("delivery", &self.delivery)
            .field("local_failure", &self.result.as_ref().err())
            .finish_non_exhaustive()
    }
}

impl McpClientReply {
    pub(super) fn failed(delivery: McpDelivery, code: FailureCode) -> Self {
        Self::error(delivery, fail(code))
    }

    fn error(delivery: McpDelivery, error: RuntimeFailure) -> Self {
        Self {
            task_registration: None,
            request_id: None,
            delivery,
            result: Err(error),
            raw_result: None,
            url_interactions: None,
            _reservation: None,
        }
    }

    fn correlated(result: Result<JsonDocument, McpRpcError>, raw_result: Option<Vec<u8>>) -> Self {
        Self {
            task_registration: None,
            request_id: None,
            delivery: McpDelivery::ResponseReceived,
            result: Ok(result),
            raw_result,
            url_interactions: None,
            _reservation: None,
        }
    }

    fn reserved(mut self, reservation: tokio::sync::OwnedSemaphorePermit) -> Self {
        self._reservation = Some(reservation);
        self
    }
}

// A queued reply still belongs to the I/O owner until the caller takes it.
// Return it without copying the result bytes or releasing their capacity permit.
struct Handoff {
    reply: Option<McpClientReply>,
    abandoned: Option<oneshot::Sender<McpClientReply>>,
}

impl Handoff {
    fn local(reply: McpClientReply) -> Self {
        Self {
            reply: Some(reply),
            abandoned: None,
        }
    }

    fn take(mut self) -> McpClientReply {
        self.reply.take().expect("unconsumed reply")
    }
}

impl Drop for Handoff {
    fn drop(&mut self) {
        if let (Some(sender), Some(reply)) = (self.abandoned.take(), self.reply.take()) {
            let _ = sender.send(reply);
        }
    }
}

type Slot = Arc<tokio::sync::OnceCell<Result<Arc<Wire>, RuntimeFailure>>>;
type SessionKey = (Digest, i64, Digest);

#[derive(Default)]
struct RegistryState {
    sessions: BTreeMap<SessionKey, SessionEntry>,
    // Borrowable sessions may be evicted before their transports finish closing.
    // Keep every started wire here until its bounded cleanup completes.
    wires: Vec<Arc<Wire>>,
    // Bounded, non-evicting high-water marks outlive transport reclamation.
    generations: BTreeMap<Digest, i64>,
}

#[derive(Clone)]
struct SessionEntry {
    slot: Slot,
    stop: Arc<McpCancellation>,
    lifetime: Arc<McpCancellation>,
    run_owned: bool,
}

type Registry = Arc<Mutex<RegistryState>>;

enum Command {
    Open {
        owner: McpOwner,
        server: ServerIdentity,
        endpoint: McpEndpoint,
        limits: Limits,
        lifetime: Arc<McpCancellation>,
        reply: oneshot::Sender<Result<Arc<Wire>, RuntimeFailure>>,
    },
    Request {
        queued_at: std::time::Instant,
        parent: Option<Arc<McpHostWorkReceipt>>,
        task_key: Option<Digest>,
        wire: Arc<Wire>,
        request: McpRequest,
        context: Option<McpAttemptContext>,
        reply: oneshot::Sender<Handoff>,
        reservation: tokio::sync::OwnedSemaphorePermit,
    },
}

/// Explicit native client owner. A dedicated I/O reactor retains sessions across
/// short-lived caller reactors. Use `shutdown` to acknowledge bounded cleanup.
pub struct NativeMcpClient {
    sender: mpsc::Sender<Command>,
    timeout_ms: u64,
    shutdown_timeout: Duration,
    stop: Arc<McpCancellation>,
    finished: tokio::sync::watch::Receiver<Option<Result<(), FailureCode>>>,
    authentication: auth::AuthenticationMonitor,
}

impl NativeMcpClient {
    /// Starts a bounded transport owner. Host-owned service handlers require
    /// persistence and authorization, and execute on separate bounded workers.
    /// Prepares pinned offline protocol validators before transport startup and
    /// request deadlines, including clients without callback handlers.
    ///
    /// # Errors
    /// Returns unsupported service configuration or inability to launch the I/O owner.
    pub fn new(config: McpClientConfig) -> Result<Self, RuntimeFailure> {
        if let Some(settings) = config.task_receiver {
            McpTaskReceiver::new(config.clone(), settings)?;
        }
        // A declaration alone must never advertise a nonfunctional service.
        if !config.handlers.is_empty()
            && (config.persistence.is_none() || config.authorizer.is_none())
        {
            return Err(fail(FailureCode::Profile));
        }
        // Prepare pinned notification validators before any transport deadline or
        // idle reception begins, including catalog-only clients without handlers.
        htlk_analyzer::mcp_schema_validators().map_err(FailureCode::Profile.redact())?;
        let timeout_ms = config.limits.timeout_ms;
        let shutdown_timeout = config.options.timing.shutdown;
        let authentication = config.authentication.clone();
        let (sender, receiver) = mpsc::channel(config.limits.pending_requests);
        let dispatcher = sender.clone();
        let stop = Arc::new(McpCancellation::new());
        let executors = workers::Executors::launch(&config, stop.clone())?;
        let owner_stop = stop.clone();
        let (finished, completion) = tokio::sync::watch::channel(None);
        std::thread::Builder::new()
            .name("htlk-mcp-client".into())
            .spawn(move || {
                actix::System::new().block_on(async move {
                    let supervisor = Supervisor {
                        registry: Registry::default(),
                        config: Arc::new(config),
                        stop: owner_stop,
                        epochs: Arc::new(AtomicU64::new(1)),
                        executors,
                        dispatcher,
                    };
                    let result = supervisor.serve(receiver).await;
                    finished.send_replace(Some(result));
                });
            })
            .map_err(FailureCode::McpTransport.redact())?;
        Ok(Self {
            sender,
            timeout_ms,
            stop,
            shutdown_timeout,
            finished: completion,
            authentication,
        })
    }

    /// Opens or borrows the exact owner/generation/server session. Higher owner
    /// generations cancel older local sessions; lower generations are rejected.
    /// Endpoints are trusted host data, never values read from a workflow.
    ///
    /// # Errors
    /// Returns configuration, cancellation, negotiation, identity, or transport failure.
    pub async fn open(
        &self,
        owner: McpOwner,
        server: ServerIdentity,
        endpoint: McpEndpoint,
        limits: Limits,
        lifetime: Arc<McpCancellation>,
    ) -> Result<McpClientSession, RuntimeFailure> {
        limits.validate().map_err(FailureCode::Profile.redact())?;
        let (reply, receive) = oneshot::channel();
        tokio::time::timeout(Duration::from_millis(self.timeout_ms), async {
            self.sender
                .send(Command::Open {
                    owner,
                    server,
                    endpoint,
                    limits,
                    lifetime,
                    reply,
                })
                .await
                .map_err(FailureCode::McpTransport.redact())?;
            let wire = receive
                .await
                .map_err(FailureCode::McpTransport.redact())??;
            Ok(McpClientSession {
                sender: self.sender.clone(),
                wire,
            })
        })
        .await
        .map_err(FailureCode::McpTimeout.redact())?
    }

    /// Permanently stops the owner and acknowledges bounded cleanup (two seconds).
    ///
    /// # Errors
    /// Returns an owner shutdown timeout or lost acknowledgement.
    pub async fn shutdown(&self) -> Result<(), RuntimeFailure> {
        self.stop.cancel();
        let mut finished = self.finished.clone();
        let result =
            tokio::time::timeout(self.shutdown_timeout, finished.wait_for(Option::is_some))
                .await
                .map_err(FailureCode::McpTimeout.redact())?
                .map_err(FailureCode::McpTransport.redact())?;
        result
            .ok_or_else(FailureCode::Invariant.on_missing())?
            .map_err(fail)
    }

    /// Watches protected credential failures and HTTP challenges, including those
    /// preventing initialization. Only the latest concern is retained; sequence
    /// gaps expose loss. Acquiring credentials never automatically replays work.
    pub fn authentication_concerns(&self) -> auth::McpAuthenticationConcerns {
        self.authentication.subscribe()
    }
}

async fn drain_shutdown(
    timeout: Duration,
    registry: &Registry,
    jobs: &mut tokio::task::JoinSet<()>,
) -> Result<(), FailureCode> {
    let wires = std::mem::take(&mut registry.lock().map_err(|_| FailureCode::Invariant)?.wires);
    for wire in wires {
        jobs.spawn(async move { wire.close().await });
    }
    let result =
        tokio::time::timeout(timeout, async { while jobs.join_next().await.is_some() {} }).await;
    if result.is_err() {
        jobs.abort_all();
        return Err(FailureCode::McpTimeout);
    }
    Ok(())
}

impl Drop for NativeMcpClient {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// A checked initialized session handle. Clones share this exact epoch; closing any
/// clone closes the session. No clone can initialize a replacement under this handle.
#[derive(Clone)]
pub struct McpClientSession {
    sender: mpsc::Sender<Command>,
    wire: Arc<Wire>,
}

impl McpClientSession {
    /// Announces changed host roots when a roots provider and its change service
    /// were installed before initialization. The notification performs no roots
    /// read and no filesystem access; the peer can explicitly request roots/list.
    ///
    /// # Errors
    /// Returns unsupported configuration, cancellation, capacity or owner failure.
    pub async fn roots_changed(
        &self,
        cancellation: Arc<McpCancellation>,
    ) -> Result<McpNotificationReply, RuntimeFailure> {
        self.wire.roots_changed(cancellation).await
    }

    pub(crate) fn persistence(&self) -> Option<&McpClientPersistence> {
        self.wire.persistence()
    }

    pub(crate) fn fresh_task_key(&self) -> Digest {
        self.wire.fresh_task_key()
    }

    /// Immutable representation limits applied to this initialized session.
    pub fn representation_limits(&self) -> &Limits {
        self.wire.representation_limits()
    }

    /// Transport and graph task budgets for this session.
    pub fn client_options(&self) -> &McpClientOptions {
        self.wire.client_options()
    }

    /// Immutable client resource limits governing this session.
    pub fn client_limits(&self) -> &McpClientLimits {
        self.wire.client_limits()
    }

    /// Immutable session owner and generation.
    pub fn owner(&self) -> &McpOwner {
        &self.wire.owner
    }

    /// Transport epoch, distinct from owner generation.
    pub fn epoch(&self) -> u64 {
        self.wire.epoch
    }

    /// Durable store-scoped session identity, absent for ephemeral clients.
    pub fn durable_identity(&self) -> Option<Digest> {
        self.wire.stored_session.as_ref().map(|session| session.id)
    }

    /// Session termination reason, observable independently of the event queue.
    pub fn ended(&self) -> Option<McpSessionEnd> {
        *self.wire.ended.borrow()
    }

    /// Whether idle server events are available. HTTP starts unknown until the GET
    /// result is observed; 405 sets false while ordinary POST operations remain usable.
    pub fn server_events_available(&self) -> Option<bool> {
        *self.wire.server_events.borrow()
    }

    /// Exact initialized compound server identity.
    pub fn server(&self) -> &ServerIdentity {
        &self.wire.server
    }

    /// Exact server initialization result, including negotiated capabilities.
    pub fn initialization(&self) -> &JsonDocument {
        self.wire
            .initialization
            .get()
            .expect("only initialized sessions are public")
    }

    /// Sends a bounded raw protocol operation on the persistent I/O owner. This is
    /// a trusted host API; runtime graph operations separately admit, journal and
    /// authorize dispatch. Caller cancellation never proves remote work was undone.
    pub async fn request(
        &self,
        method: &str,
        params: JsonDocument,
        cancellation: Arc<McpCancellation>,
    ) -> McpClientReply {
        self.invoke(
            self.wire
                .default_request(method, params.value().clone(), cancellation),
        )
        .await
    }

    /// Sends a request with explicit per-operation bounds and optional verified
    /// protocol deduplication key. Per-call limits never shrink later requests.
    pub async fn invoke(&self, request: McpRequest) -> McpClientReply {
        self.invoke_context(request, None).await
    }

    pub(crate) async fn invoke_context(
        &self,
        request: McpRequest,
        context: Option<McpAttemptContext>,
    ) -> McpClientReply {
        self.invoke_task_context(request, context, None).await
    }

    pub(crate) async fn invoke_task_context(
        &self,
        request: McpRequest,
        context: Option<McpAttemptContext>,
        task_key: Option<Digest>,
    ) -> McpClientReply {
        self.invoke_parent(request, context, task_key, None).await
    }

    pub(super) async fn invoke_parent(
        &self,
        request: McpRequest,
        context: Option<McpAttemptContext>,
        task_key: Option<Digest>,
        parent: Option<Arc<McpHostWorkReceipt>>,
    ) -> McpClientReply {
        if [request.timeout_ms, request.cancellation_grace_ms]
            .into_iter()
            .any(|ms| crate::mcp::valid_timeout(ms).is_err())
        {
            return McpClientReply::failed(McpDelivery::NotSent, FailureCode::Profile);
        }
        let (reply, receive) = oneshot::channel();
        let cancellation = request.cancellation.clone();
        if cancellation.is_cancelled() || self.wire.stop.is_cancelled() {
            return McpClientReply::failed(McpDelivery::NotSent, FailureCode::Cancelled);
        }
        let reservation = match self.wire.reserve_request(&request) {
            Ok(reservation) => reservation,
            Err(error) => {
                return McpClientReply::error(McpDelivery::NotSent, error);
            },
        };
        let send = self.sender.send(Command::Request {
            queued_at: std::time::Instant::now(),
            parent,
            task_key,
            wire: self.wire.clone(),
            request,
            context,
            reply,
            reservation,
        });
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => return McpClientReply::failed(McpDelivery::NotSent, FailureCode::Cancelled),
            sent = send => if sent.is_err() { return McpClientReply::failed(McpDelivery::NotSent, FailureCode::McpTransport); }
        }
        receive.await.map(Handoff::take).unwrap_or_else(|_| {
            McpClientReply::failed(McpDelivery::PossiblySent, FailureCode::McpTransport)
        })
    }

    /// Closes this exact epoch with bounded transport cleanup.
    ///
    /// # Errors
    /// Returns owner unavailability or cleanup timeout.
    pub async fn close(&self) -> Result<(), RuntimeFailure> {
        self.wire.stop.cancel();
        let mut closed = self.wire.closed.subscribe();
        tokio::time::timeout(
            self.client_options().timing.session_close,
            closed.wait_for(|done| *done),
        )
        .await
        .map_err(FailureCode::McpTimeout.redact())?
        .map(|_| ())
        .map_err(FailureCode::McpTransport.redact())
    }
}

impl Supervisor {
    async fn serve(&self, mut receiver: mpsc::Receiver<Command>) -> Result<(), FailureCode> {
        let stop = &self.stop;
        let config = &self.config;
        let mut jobs = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                                    biased;
                                    _ = stop.cancelled() => break,
                                    _ = jobs.join_next(), if !jobs.is_empty() => {},
                                    command = receiver.recv() => match command {
                                        Some(Command::Open { owner, server, endpoint, limits, lifetime, reply }) => {
                                            if jobs.len() >= config.limits.pending_requests {
                                                let _ = reply.send(Err(fail(FailureCode::McpTransport)));
                                                continue;
                                            }
            let supervisor=self.clone();
            jobs.spawn(async move {
            let result=supervisor.open(Opening{owner,server,endpoint,limits,lifetime}).await;
                                                let _ = reply.send(result);
                                            });
                                        }
                                         Some(Command::Request { wire, mut request, context, task_key, reply, reservation, parent, queued_at }) => {
                                            if jobs.len() >= config.limits.pending_requests {
                                                let _ = reply.send(Handoff::local(McpClientReply::failed(McpDelivery::NotSent, FailureCode::McpTransport)));
                                                continue;
                                            }
                                             jobs.spawn(async move {
                                                 let elapsed = queued_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
                                                 request.timeout_ms = request.timeout_ms.saturating_sub(elapsed);
                                                 if request.timeout_ms == 0 {
                                                     let _ = reply.send(Handoff::local(McpClientReply::failed(McpDelivery::NotSent, FailureCode::McpTimeout)));
                                                     return;
                                                 }
                                                 let outcome = wire.invoke_parent(request, context.clone(), task_key, parent.clone()).await.reserved(reservation);
                                                 if let Some(parent) = parent
                                                     && parent.retain_native_outcome(&outcome).await.is_err()
                                                 {
                                                     wire.stop.cancel();
                                                 }
                                                 wire.hand_off(reply, context.as_ref(), outcome).await;
                                            });
                                        }
                                        None => break,
                                    },
                                }
        }
        receiver.close();
        stop.cancel();
        drain_shutdown(config.options.timing.drain, &self.registry, &mut jobs).await
    }
}
