//! Actix supervision of fenced durable graph execution.
mod approval;
mod artifacts;
mod boundary;
mod checkpoint;
mod composite;
mod control;
mod coordinator;
mod discovery;
mod extension;
pub use extension::{CloseWait, ExtensionReceipt, ExtensionRequest};
mod host;
mod inspection;
mod mcp;
pub use mcp::{
    McpEvidenceKind, McpEvidencePayload, McpEvidenceView, McpInferenceSelection,
    ProtectedInferenceRevision,
};
mod processing;
mod recovery;
pub use processing::{ProcessingBudget, ProcessingGrant};
mod retry;
pub use inspection::{
    AttemptView, DecisionView, GraphView, HistoryEntry, HistoryPage, NodeView, OutcomeView,
    RunView, ScopeView, WaitView,
};
mod waits;
mod working;
pub use host::{CancelReceipt, ReplyReceipt};
pub use waits::WaitPolicy;
pub use working::WorkingLimits;
mod frame;
mod model;
mod step;
use crate::{
    Runtime, RuntimeError,
    failure::FailureCode,
    identity::RunId,
    store::{Acquisition, DeadlineObservation, RunLease, StoreError},
};
use actix::WeakAddr;
use actix::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    sync::Arc,
    time::{Duration, Instant},
};
pub(crate) use step::with_checks;

/// Best-effort hints to a trusted host after a durable execution commit.
/// Hosts must read current state with normal authorization and tolerate lost,
/// repeated or stale hints, including after recovery or changes of ownership.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionBoundary {
    /// A wait may now be available for inspection.
    InputWait(RunId),
    /// A terminal outcome may now be available for export.
    Terminal(RunId),
}

impl Runtime {
    /// Attach a bounded, nonblocking wake-up channel. Never used for scheduling,
    /// delivery guarantees, or as a substitute for journal or export evidence.
    #[must_use]
    pub fn with_execution_boundaries(
        mut self,
        sender: tokio::sync::mpsc::Sender<ExecutionBoundary>,
    ) -> Self {
        self.boundaries = Some(sender);
        self
    }
}

/// Host-selected coordination scope, independent of graph authorization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionScope {
    /// Coordinate every eligible nonterminal run in the store.
    #[default]
    All,
    /// Start empty and coordinate only runs explicitly attached by the host.
    /// Admission, inspection and host-command notifications never attach a run.
    Attached,
}

pub(crate) const MAX_PURE_STEPS: usize = 64;

/// Finite worker, mailbox, ownership and polling settings.
#[derive(Clone, Debug)]
pub struct ExecutionConfig {
    /// Which runs may acquire ownership, recover, enforce deadlines or execute.
    pub scope: ExecutionScope,
    /// Finite lifetime attachment-set bound, separate from concurrent `max_runs`.
    pub max_attached_runs: usize,
    /// Concurrent calculation workers; network attempts never become pure retries.
    pub workers: usize,
    /// Maximum locally coordinated runs.
    pub max_runs: usize,
    /// Ownership lease duration in milliseconds.
    pub lease_ms: i64,
    /// Active scheduling and retry interval. Idle discovery uses hints and the
    /// next known eligibility, with reconciliation at least every reconciliation interval or this
    /// interval, whichever is longer.
    pub poll_interval: Duration,
    /// Maximum ready local decisions committed together within a scope.
    /// Includes scope setup and settlement, guards, admission, skips and pure eval completion.
    /// One preserves independently pinnable transitions; two through 64 opt in.
    /// With processing accounting, one grant covers one bounded local batch.
    pub pure_batch_steps: usize,
}

/// Scheduler ceilings, reconciliation and working cache settings.
#[derive(Clone, Debug)]
pub struct ExecutionOptions {
    /// Idle reconciliation interval, floored by active polling.
    pub reconciliation_interval: Duration,
    /// Maximum active poll interval.
    pub max_poll_interval: Duration,
    /// Deployment worker ceiling.
    pub worker_ceiling: usize,
    /// Concurrent run ceiling.
    pub run_ceiling: usize,
    /// Lifetime attachment ceiling.
    pub attachment_ceiling: usize,
    /// Minimum lease; allow at least three milliseconds for renewal.
    pub min_lease_ms: i64,
    /// Per-coordinator scheduling cache limits.
    pub working: WorkingLimits,
}

impl Default for ExecutionOptions {
    fn default() -> Self {
        Self {
            reconciliation_interval: Duration::from_millis(250),
            max_poll_interval: Duration::from_secs(10),
            worker_ceiling: 64,
            run_ceiling: 4096,
            attachment_ceiling: 4096,
            min_lease_ms: 100,
            working: WorkingLimits::default(),
        }
    }
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            scope: ExecutionScope::All,
            max_attached_runs: 4096,
            workers: 2,
            max_runs: 64,
            lease_ms: 30000,
            poll_interval: Duration::from_millis(20),
            pure_batch_steps: 1,
        }
    }
}

/// A running execution service. Dropping control Runtime data does not rewrite run
/// outcomes; shutdown stops workers and preserves durable state for recovery.
#[derive(Clone)]
pub struct ExecutionEngine {
    address: Addr<Supervisor>,
    termination: tokio::sync::watch::Receiver<()>,
}

impl ExecutionConfig {
    fn valid(&self, options: &ExecutionOptions) -> bool {
        (1..=options.worker_ceiling).contains(&self.workers)
            && (1..=options.run_ceiling).contains(&self.max_runs)
            && (1..=options.attachment_ceiling).contains(&self.max_attached_runs)
            && options.min_lease_ms >= 3
            && self.lease_ms >= options.min_lease_ms
            && !self.poll_interval.is_zero()
            && self.poll_interval <= options.max_poll_interval
            && !options.reconciliation_interval.is_zero()
            && Instant::now()
                .checked_add(self.poll_interval.max(options.reconciliation_interval))
                .is_some()
            && self.pure_batch_steps > 0
    }
}

impl ExecutionEngine {
    /// Starts supervision inside the application's Actix system. Source admission
    /// can be used separately; this service consumes durable work and recovery hints.
    ///
    /// # Errors
    /// Returns missing Actix context, invalid finite configuration, or an already
    /// running engine attached to this runtime.
    pub fn launch(runtime: Arc<Runtime>, config: ExecutionConfig) -> Result<Self, RuntimeError> {
        Self::launch_with_options(runtime, config, ExecutionOptions::default())
    }

    /// Launches supervision with explicit scheduling budgets.
    ///
    /// # Errors
    /// Rejects invalid settings, missing Actix context or duplicate supervision.
    pub fn launch_with_options(
        runtime: Arc<Runtime>,
        config: ExecutionConfig,
        options: ExecutionOptions,
    ) -> Result<Self, RuntimeError> {
        if System::try_current().is_none()
            || !config.valid(&options)
            || config.pure_batch_steps > runtime.tuning.max_pure_batch_steps
        {
            return Err(RuntimeError::failure(FailureCode::Profile));
        }
        // Reserve routing before starting any workers. Concurrent launches must
        // never leave two supervisors sharing a single host-command address.
        let mut execution = runtime.execution.lock().map_err(RuntimeError::invariant)?;
        if execution
            .as_ref()
            .and_then(WeakAddr::upgrade)
            .is_some_and(|address| address.connected())
        {
            return Err(RuntimeError::failure(FailureCode::Profile));
        }
        let (lifetime, termination) = tokio::sync::watch::channel(());
        let factory = lifetime.clone();
        let workers = SyncArbiter::start(config.workers, move || Worker {
            _lifetime: factory.clone(),
        });
        let address = Supervisor {
            lifetime,
            stop: Arc::new(crate::mcp::McpCancellation::new()),
            runtime: runtime.clone(),
            config,
            options,
            workers,
            active: BTreeMap::new(),
            attached: BTreeSet::new(),
            polling: false,
            hinted: false,
            wake: None,
            next_eligible: None,
            cursor: None,
        }
        .start();
        *execution = Some(address.downgrade());
        Ok(Self { address, termination })
    }

    /// Select an existing run for this engine's lifetime. Repetition is idempotent;
    /// attaching an already terminal run adds no entry. Prior attachments remain
    /// in the bounded set even after completion.
    /// An `Attached` engine does no background run work before this call. Selection
    /// does not grant policy authority, restart deadlines or create an admission.
    /// The set is additive: use shutdown/new engine to select a different scope.
    ///
    /// # Errors
    /// Returns an unknown run, exhausted attachment capacity or stopped engine.
    pub async fn attach_run(&self, run: &RunId) -> Result<(), RuntimeError> {
        self.address
            .send(AttachRun(run.clone()))
            .await
            .map_err(RuntimeError::invariant)?
    }

    /// Stops local coordination without changing terminal outcomes or redispatching
    /// effects. Restart reacquires ownership after existing leases expire.
    ///
    /// # Errors
    /// Returns unavailable supervisor.
    pub async fn shutdown(&self) -> Result<(), RuntimeError> {
        self.address
            .send(Stop)
            .await
            .map_err(RuntimeError::invariant)
    }

    /// Request shutdown and wait for this engine's supervisor, coordinators and
    /// calculation workers to release their local execution resources. Requires
    /// only this handle. Concurrent and repeated calls share the same evidence.
    ///
    /// A failed stop request alone cannot confirm termination. A cancelled or
    /// timed-out wait may be retried. This does not close the store or separately
    /// owned transports, confirm remote cancellation, or transfer durable leases.
    pub async fn shutdown_and_confirm(&self) {
        self.address.do_send(Stop);
        // No values are published. Only the last execution owner's drop closes it.
        let mut termination = self.termination.clone();
        while termination.changed().await.is_ok() {}
    }
}

struct Worker {
    _lifetime: tokio::sync::watch::Sender<()>,
}

impl Actor for Worker {
    type Context = SyncContext<Self>;
}

struct Work {
    stop: Arc<crate::mcp::McpCancellation>,
    runtime: Arc<Runtime>,
    lease: RunLease,
    recovering: bool,
    pure_batch_steps: usize,
    working: working::Slot,
}

impl Message for Work {
    type Result = (Result<step::Progress, RuntimeError>, working::Slot);
}

impl Handler<Work> for Worker {
    type Result = MessageResult<Work>;

    fn handle(&mut self, msg: Work, _: &mut Self::Context) -> Self::Result {
        if msg.stop.is_cancelled() {
            return MessageResult((Ok(step::Progress::Blocked), None));
        }
        let cell = std::cell::RefCell::new(msg.working);
        let work = Box::pin(processing::drive(
            msg.runtime,
            msg.lease,
            msg.recovering,
            msg.pure_batch_steps,
            msg.stop,
        ));
        let mut run = std::pin::pin!(working::WORKING.scope(cell, work));
        let result = System::new().block_on(run.as_mut());
        let cache = run
            .as_mut()
            .take_value()
            .and_then(std::cell::RefCell::into_inner);
        MessageResult((result, cache))
    }
}

pub(crate) struct Supervisor {
    stop: Arc<crate::mcp::McpCancellation>,
    runtime: Arc<Runtime>,
    config: ExecutionConfig,
    options: ExecutionOptions,
    workers: Addr<Worker>,
    active: BTreeMap<RunId, Addr<Coordinator>>,
    attached: BTreeSet<RunId>,
    polling: bool,
    hinted: bool,
    wake: Option<SpawnHandle>,
    next_eligible: Option<Instant>,
    cursor: Option<RunId>,
    lifetime: tokio::sync::watch::Sender<()>,
}

impl Actor for Supervisor {
    type Context = Context<Self>;

    fn started(&mut self, ctx: &mut Self::Context) {
        ctx.set_mailbox_capacity(64);
        ctx.notify(Poll);
    }

    fn stopped(&mut self, ctx: &mut Self::Context) {
        self.stop.cancel();
        // A delayed stop from an earlier engine cannot detach its replacement.
        if let Ok(mut execution) = self.runtime.execution.lock()
            && execution
                .as_ref()
                .and_then(WeakAddr::upgrade)
                .is_some_and(|address| address == ctx.address())
        {
            *execution = None;
        }
    }
}

struct Poll;

impl Message for Poll {
    type Result = ();
}

pub(crate) fn hint(runtime: &Runtime) {
    if let Ok(address) = runtime.execution.lock()
        && let Some(address) = address.as_ref().and_then(WeakAddr::upgrade)
    {
        address.do_send(Poll);
    }
}

struct AttachRun(RunId);

impl Message for AttachRun {
    type Result = Result<(), RuntimeError>;
}

impl Handler<AttachRun> for Supervisor {
    type Result = AtomicResponse<Self, Result<(), RuntimeError>>;

    fn handle(&mut self, msg: AttachRun, _: &mut Self::Context) -> Self::Result {
        let runtime = self.runtime.clone();
        AtomicResponse::new(Box::pin(
            async move {
                runtime
                    .store
                    .run_header(&msg.0)
                    .await
                    .map_err(RuntimeError::from)
            }
            .into_actor(self)
            .map(|result, actor, ctx| {
                let header = result?;
                if actor.config.scope == ExecutionScope::Attached
                    && !header.status.is_terminal()
                    && !actor.attached.contains(&header.run_id)
                {
                    if actor.attached.len() >= actor.config.max_attached_runs {
                        return Err(RuntimeError::failure(FailureCode::Budget));
                    }
                    actor.attached.insert(header.run_id);
                }
                ctx.notify(Poll);
                Ok(())
            }),
        ))
    }
}

struct Finished(RunId);

impl Message for Finished {
    type Result = ();
}

impl Handler<Finished> for Supervisor {
    type Result = ();

    fn handle(&mut self, msg: Finished, ctx: &mut Self::Context) {
        self.active.remove(&msg.0);
        ctx.notify(Poll);
    }
}

struct Stop;

impl Message for Stop {
    type Result = ();
}

impl Handler<Stop> for Supervisor {
    type Result = ();

    fn handle(&mut self, _: Stop, ctx: &mut Self::Context) {
        self.stop.cancel();
        for (_, actor) in std::mem::take(&mut self.active) {
            actor.do_send(Stop)
        }
        ctx.stop();
    }
}

struct Coordinator {
    stop: Arc<crate::mcp::McpCancellation>,
    runtime: Arc<Runtime>,
    config: ExecutionConfig,
    options: ExecutionOptions,
    run: RunId,
    owner: String,
    state: CoordinationState,
    busy: bool,
    renewing: bool,
    workers: Addr<Worker>,
    parent: WeakAddr<Supervisor>,
    initial_time: i64,
    renew_after: i64,
    checking: bool,
    deadlines: Option<DeadlineObservation>,
    deadline_wake: Option<(Instant, SpawnHandle)>,
    deadline_hint: Option<i64>,
    verified_inputs: recovery::VerifiedInputs,
    working: working::Slot,
    _lifetime: tokio::sync::watch::Sender<()>,
}

enum CoordinationState {
    Acquiring,
    Recovering(RunLease),
    Ready(RunLease),
    // Provider state pins the owner even while no processing grant is held.
    Waiting { lease: RunLease, wake_at: i64 },
}

impl CoordinationState {
    fn lease(&self) -> Option<&RunLease> {
        match self {
            Self::Acquiring => None,
            Self::Recovering(lease) | Self::Ready(lease) | Self::Waiting { lease, .. } => {
                Some(lease)
            },
        }
    }

    fn is_recovered(&self) -> bool {
        matches!(self, Self::Ready(_) | Self::Waiting { .. })
    }

    fn mark_recovered(&mut self) {
        if let Self::Recovering(lease) = self {
            *self = Self::Ready(lease.clone());
        }
    }
}

struct CheckDeadline;

impl Message for CheckDeadline {
    type Result = ();
}

struct RenewLease;

impl Message for RenewLease {
    type Result = ();
}

struct Pulse;

impl Message for Pulse {
    type Result = ();
}
