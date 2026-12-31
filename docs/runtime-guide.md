# Embedding and operating the runtime

HTLK is a Rust library. Your application is the host: it authenticates callers,
selects implementations and policy, supplies values, and presents results. The
[user guide](user-guide.md) introduces graph authoring; this guide explains the
host lifecycle. The [runtime specification](../specs/runtime-spec.md) is normative.

## Start from a runnable host

A host that polls for waits or completion can install a bounded Tokio channel
with `Runtime::with_execution_boundaries` before sharing the service. Treat
`ExecutionBoundary` as a hint to recheck the named run using the caller's
normal access. Keep a periodic reconciliation pass. Notifications may be
dropped on overflow, disconnect, cancellation or restart and may be repeated
on retry. The runtime never waits for a subscriber or changes journal data for it.

During a tool call and a reply to a resident wait, the worker sets aside its
bounded scheduling records. None are available for authorization, recovery
validation or choosing whether to accept the response. After the receipt,
the worker can retain these records if the journal sequence advanced by
exactly one and the next scheduler snapshot agrees. An intervening write
or ownership change requires a reload. Older final records are evicted
under pressure. A discarded guard or a sequence gap also disables inference
of missing guards for locally opened scopes.

```console
cargo run --example runtime_workflow --locked
```

This credential-free example compiles source, registers executables, attaches source
metadata, opens a planning wait, joins graphs, installs an extension atomically,
inspects results, and reads output artifacts. A second workflow uses a scripted
tool and a separately authenticated approver. Read
[`examples/runtime_workflow.rs`](../examples/runtime_workflow.rs) alongside it.
The interactive tutorial's [`host.rs`](../examples/interactive_guide/host.rs) is a
smaller introduction to the same APIs.

## Separate execution from registration

For new deployments give each runtime one durable SQLite file for **all**
its runs and open a separate management database for the deployment.
Multiple runtimes can share that database. This fragment assumes
trusted `registry` and `policy` handles:

```rust,ignore
use htlk_runtime::{Runtime, store::{DataStore, ExecutionStore}};

let data = DataStore::open_sqlite("registrations.sqlite", Default::default()).await?;
let local = ExecutionStore::initialize("runtime-a.sqlite", Default::default(), &data).await?;
let runtime = Runtime::new(local.clone(), registry, policy, Default::default())?
    .with_data_store(data.clone())?;
```

With `sqlite,postgres`, substitute `DataStore::initialize_postgres(settings,
Default::default()).await?` for the management file. Use a dedicated empty schema,
then `DataStore::open_postgres` for subsequent connections. Management holds
registrations and detached source evidence. A start or extension pins a
verified executable in the runtime file. It retains the journal, input and
output artifacts, MCP evidence, waits, ownership and inspection history.
Keep interacting runs, artifact references and joint MCP accounting on the
same owner. Use the local handle for durable `McpClientPersistence`.
Separate databases cannot enforce one combined quota.

Keep a host directory mapping `local.owner()` to the runtime serving that
file. After authenticating the caller, look up a retry with
`data.start_owner(&context, fingerprint, key).await?`. The first
assignment wins, even if its local admission later fails. A concurrent start
at another owner is fenced. Retry at the assigned owner with the original
arguments. Only the local receipt confirms acceptance. Assignments outlive
receipt expiry; use a fresh key for new work. Keep the original management
namespace and its assignments intact. Do not fail over from a missing owner.

On restart use `ExecutionStore::open(path, config)` so a missing file cannot
silently create another owner. Pass that handle to `Runtime::new`. Accepted
work can recover without attaching management. Existing receipts can still be
reconciled under current policy. Registration, new starts and new extensions
require management, even on cache hits. To resume those operations construct
the service with `with_data_store` before launching its engine. Never replace a lost file with a reporting
database or run two writable copies. Close both connections separately after
confirmed engine shutdown.

For optional administrative discovery, run `DataStore::report_until` in a
host task with a stop channel, or call `publish_changes` for one bounded
page. Use a separate management connection for an independent reporting
queue. `summaries` returns only the runtime identifier, run ID, sequence
and status. Authorize access in the host. Results can lag; route commands
and authoritative reads back to the execution owner. On an error reconnect
and restart delivery. `replay_reports` resets just the owner's reporting
cursor, retaining newer results during replay. Neither operation acknowledges
host outbox messages or changes start assignments.

### Moving from combined stores

`SqliteStore` and `PostgresStore` remain available for deployments that
keep execution and registration together. The split layouts reject those
files and schemas. There is no automatic conversion of prior histories.

1. Keep the original service, compatible native implementations and store
   available for existing runs, receipts, callbacks and artifact reads.
   A matching database version alone does not establish executable compatibility.
2. Provision a fresh management namespace and a fresh execution file per
   runtime. Compile and register graphs under the new native profile.
3. Route only new work to the new deployment. Keep retries, including starts
   with unknown outcomes, on the original route. Do not resubmit an old
   request in a new namespace: its previous receipt cannot prevent another
   execution there. Drain outstanding work and honor retention before retiring
   an old service.

## Configure the host

An inspection host that reopens the same store may pass a clone of one
`InspectionDocuments` to `Store::with_inspection_documents`. Keep this handle
within the store's trust boundary. It retains at most one decoded executable
and its authored identities, potentially including literal user data, until
replacement or drop. Each lookup still reads the durable envelope and compares
the bytes, fingerprint and codec limits. Authorization, records, run status
and projection positions are checked independently on every request.

The source compiler can share checked scopes across declarations within one
compilation. Runtime admission independently verifies the executable. Repeated
JSON type checks and regex matches in one local decision group retain their
normal deterministic evaluation charges. The PostgreSQL statement cache can
also remember bounded SQL translations on the same connection. Setting the
statement capacity to zero disables both kinds of SQL caching.

Opening an existing PostgreSQL store takes a shared layout lock. Only
initialization can create layout objects and it still excludes concurrent
openers and run writers. When accepting or recovering an artifact, the common
PostgreSQL path projects the live producer and evidence together. Recovery
still checks content bytes, final producer outputs and exact slot ownership.
Missing evidence follows the original validation path, including repair of a
derived slot only after all authoritative evidence has passed.

For pure expression helpers, [link selected standard libraries or all categories](function-library.md#link-libraries-in-rust)
before constructing the compiler and runtime.

Construct a `NativeRegistry`, link the finite policy with `link_policy`, and use
that profile, policy, complete library manifests, and default native schema options
in the compiler. Runtime verification independently checks the same selections.
An empty registry does not install optional libraries; the [MCP guide](mcp-guide.md)
explains the content library and adapters.

Construct `Runtime` from the execution handle, shared immutable registry, explicit
`RuntimePolicy`, codec limits, and bounded admitted-cache capacity. There is no
default allow policy. `HostContext` must come from your authenticated session or
transport; constructing it validates representation, not identity. Ordinary graph
inputs cannot choose the principal or confer grants.

Configure each instance before opening its store or launching its engine. Start
with Rust defaults and override only the fields your host owns. For example:

```rust
use htlk_runtime::{RuntimeConfig, execution::{ExecutionConfig, ExecutionOptions}, store::StoreOptions};
use std::time::Duration;

let store_options = StoreOptions { queue_capacity: 64, ..Default::default() };
let runtime = RuntimeConfig { max_cached_executables: 32, ..Default::default() };
let engine = ExecutionConfig {
    workers: 4,
    ..Default::default()
};
let scheduling = ExecutionOptions {
    reconciliation_interval: Duration::from_millis(500),
    ..Default::default()
};
```

Pass `StoreOptions` to `Store::open_with_options` or `Store::in_memory_with_options`.
For split stores pass independent `StoreOptions` to `ExecutionStore::initialize_with_options`
and `ExecutionStore::open_with_options`, and to `DataStore::open_sqlite_with_options`,
`initialize_postgres_with_options` or `open_postgres_with_options`. Supply them again
on reopen. SQLite split constructors also accept `SqliteOptions` to set the
prepared statement cache (256 per connection; zero disables reuse). For combined
stores use `Store::open_with_sqlite_options` or `Store::in_memory_with_sqlite_options`.
`SqliteOptions::max_mcp_ancestry` and `PostgresConfig::with_max_mcp_ancestry` allow
4096 invocation/scope pairs per callback ancestry check by default. Include the
originating invocation. Keep enough capacity on reopen to validate and release
outstanding reservations; zero rejects operations requiring this walk.

Use `Runtime::with_options` to supply `RuntimeOptions` for the cache ceiling,
quiescent observations and speculative batch bytes. `RuntimeConfig` retains
cache size, retention and cancellation settings. `ExecutionEngine::launch_with_options`
checks `ExecutionConfig` against the worker, run, attachment, lease and polling
ceilings in `ExecutionOptions`. Its `working`
budgets limit rebuildable records, dependencies and bytes per coordinator.
Idle reconciliation uses the longer of the active poll and reconciliation intervals.
By default a runtime caches up to 256 verified executables (deployment ceiling
4096) and 65536 quiescent runs. A coordinator can retain up to 65536 records
and 65536 waiting entries. The working byte budget and speculative draft
budget each default to 32 MiB, also bounded by the codec. These are ceilings,
not reservations; size them with concurrent runs in mind.

Before sharing a runtime, call `Runtime::with_tuning` to supply `RuntimeTuning`.
The default `inspection_attempts` and `extension_attempts` each allow 64 total
attempts when the journal changes concurrently. One disables retries. These
limits do not cause an external call to be repeated.

Storage checks `StoreConfig::max_page_size` against `StoreOptions::page_ceiling` and SQLite's
`busy_timeout` against `max_busy_timeout`. `checkpoint_group_size` limits grouped
reads. Pass `PostgresOptions` to `PostgresConfig::with_options` to set `max_timeout` for all four deadlines;
`fetch_rows` and `statement_cache_capacity` control cursor and cache usage.
Use `StorePartitions::with_limit` for a custom partition count.

Compiler `FrontendLimits`, native schema and regex options, `InferenceLimits`,
codec `Limits`, evaluator policy and `ExtractionLimits` are independent budgets.
The codec defaults to 256 MiB per document. Frontend defaults allow 256 MiB
each for aggregate source and reports, 16384 packages, 65536 modules, 10 million
tokens, 100 million work units and 1 GiB of cumulative intermediate data.
Both default nesting depths are 64. Explicit evaluator and execution policies
still govern the work a graph can perform. Extraction and inference limits
are recorded in their respective policies; changing them changes policy identity.
`Compiler::new` uses one attempt. Use `Compiler::with_default_mcp_retry` to override it.
A custom `RetryPolicy` is emitted only where source omits `retry`; it changes
the compiled fingerprint. Runtime admission checks the emitted policy independently.

Use a file-backed `ExecutionStore` for durable split operation. SQLite in-memory stores disappear when their last
handle closes. File stores use SQLite WAL, FULL synchronization, foreign keys,
and transactional fencing. Only the current private schema version is accepted;
see [storage compatibility](runtime-internals.md#storage-compatibility).

The native adapter cannot enforce hard external token/cost budgets. Explicit hard
limits, including zero, are rejected with `E_BUDGET_UNSUPPORTED` before starting or
installing affected work. Usage estimates and compiler capability flags do not
establish a trusted hard meter.

## Choose and provision storage

For independent workload groups, configure one runtime/engine per execution
file. `store::StorePartitions` checks an
explicit host-owned partition directory. Route each tenant's atomic workload,
idempotency keys, and referenced artifacts to the same store. A generated run ID
identifies its home store by namespace; keep the partition alongside opaque
wait or artifact IDs when routing by those IDs alone. `positions()` returns one
history pin per store for paged reads, without a global commit order or a
transaction spanning partitions.

Execution engines discover runnable work on local admission and host-command hints,
at known eligibility times, and through bounded reconciliation for work written
by independent processes. With the default configuration, idle discovery checks
for otherwise unannounced work every 250 ms. Deadline checks and lease renewal
can run while execution workers are busy.

Set `ExecutionConfig::pure_batch_steps` to 2–64 to combine ready guard, admission,
skip, and pure `eval` decisions into bounded commits. One is the default. With processing
accounting, one grant covers one bounded local batch. Each logical decision remains in the journal. Inspection pins represent
the final state of each physical commit. Consumers that need to pin individual
intermediate `eval` states should leave batching disabled.
`RuntimeTuning::max_pure_batch_steps` can further restrict the 64-decision
ceiling. Each outbox row holds up to eight notices; larger batches use
multiple rows in the same commit. `batch_slice` defaults to 250 ms and is checked between
decisions, never inside an evaluation. `max_guard_index_bytes` defaults to
8 MiB **within** the draft budget. The runtime charges guard lookups as
they occur and falls back to single decisions if they exceed the allowance.

A batch can instantiate local nodes, open a child, settle a previously opened
child or select scope output guards. With a complete, current working set, a
new child can start local work in its opening batch. The first commit still
shows an active child. A later batch can settle it and continue its parent.
The scheduler revisits active scopes in canonical order. Root completion
stays separate. Only the final record revision at each commit is inspectable.
A dependent calculation can read a proposed value inside its own batch. The
runtime checks read authority and integrity there too. Proposed values remain
private until the commit succeeds. External calls and waits require a durable
boundary. Every journal entry keeps its own notification and acknowledgment.

While a coordinator holds the same lease, a reply can reuse bounded input
manifest and type checks for unchanged evidence. Recovery still verifies retained bytes,
metadata and access. A handoff or failed recovery discards these checks.

Use `Runtime::inspect_open_wait` for a reply targeting a known wait and journal
sequence. This authorizes the run and open requests. An absent result means the
caller must refresh its view. It never accepts the reply or replaces its receipt.

SQLite is enabled by default. `SqliteStore` is the compatible name for the shared
store handle's `open`/`in_memory` constructors. To enable PostgreSQL management through the
facade, select its Cargo feature:

```toml
htlk = { version = "0.3.0", features = ["postgres"] }
```

Keep `sqlite` enabled for every split runtime. A PostgreSQL-only build
(`default-features = false` with `postgres`) supports management connections
and the combined PostgreSQL API. The same feature names are available on
`htlk-runtime`. Pure evaluation can be built with neither backend;
storage construction then returns an invalid-configuration error.

Use `PostgresConfig::new` with a host-owned connection string, usually loaded from
an environment variable or secret configuration. Set its dedicated `schema` and
finite connection/lock/statement/operation deadlines. `StoreConfig` retains shared
codec/page bounds; its legacy busy timeout applies to SQLite. Native PostgreSQL
storage is qualified on PostgreSQL 16 and 18 and supports all runtime and durable
MCP operations. Select a writable primary with UTF-8 database encoding and fsync
enabled. The connection sets synchronous commit on and keeps server warnings visible
with `client_min_messages=notice`. Verified TLS uses the host's
platform certificate trust; `sslmode=disable` explicitly selects an unencrypted
local connection.

1. Provision a database and a dedicated empty HTLK schema, or grant the provisioning
   role permission to create that schema.
2. Call `DataStore::initialize_postgres(settings, config).await?` with the provisioning
   role. Empty state is initialized transactionally; foreign or incompatible state
   is rejected. The store does not automatically migrate or delete state.
3. Grant the runtime role schema USAGE, table SELECT/INSERT/UPDATE/DELETE,
   sequence USAGE/SELECT, and function EXECUTE within that HTLK schema.
4. Open the recognized state with `DataStore::open_postgres`. This path creates no
   objects. Pass the handle to `Runtime::with_data_store`.

For a combined PostgreSQL deployment use `PostgresStore::initialize` and
`PostgresStore::open` in its own schema. Pass that handle to `Runtime::new`
and clone it for durable `McpClientPersistence`; use the runtime's actual
trusted clock as well.

The checked PostgreSQL construction helper is in the
[runtime crate README](../crates/htlk-runtime/README.md#storage-backends).
Clones share one connection worker. `StoreOptions::queue_capacity` limits waiting
operations to 4096 by default. Independently opened handles use separate connections
and arbitrate through database transactions. On PostgreSQL a read-only worker
operation uses a repeatable snapshot and waits for rollback before returning.
It publishes no receipt. Writes retain the ordered commit protocol. Small
checkpoint groups and historical projections probe exact identities by key.
In the combined layout independent runs can make progress concurrently on PostgreSQL, but
journaled transactions serialize inspection publication per schema. Multi-domain
operations also take an exclusive schema-scoped gate. These boundaries preserve
fenced authority and compound callback accounting. Use the
[PostgreSQL capacity campaign](performance.md#postgresql-horizontal-capacity) to
compare adding processes against one store with adding independent stores. Size
host connection counts, leases and workflow deadlines for observed database/provider
latency; reopening does not extend saved deadlines.

For combined PostgreSQL backup/restore, retain the complete schema, including namespace, counters,
sequences, receipts, journal, artifact bytes and protected MCP evidence. Use
PostgreSQL logical backup/restore or physical/PITR procedures appropriate to the
deployment. Quiesce owners before logical restoration and resume only one
authoritative destination. Replication/failover configuration must retain the
committed database copy on which recovery relies. Recovery reacquires higher
fences and reconciles stored work; it does not recall providers just because the
database or runtime restarted. In a split deployment, the PostgreSQL schema
contains management data only. It cannot recover a lost execution file.

An operational storage failure is separate from a confirmed workflow outcome.
`StoreError::CommitUnknown` means commit acknowledgment or synchronous replication
confirmation is uncertain. PostgreSQL can commit locally, cancel its replication
wait, and return a warning with an otherwise successful COMMIT response. HTLK treats
any COMMIT warning as uncertain and makes the connection unusable. Initialization
and opening use the same protection; uncertain initialization may have created a
complete recognized schema. Reopen to inspect/reconcile rather than assuming rollback.
For an uncertain management assignment, look up the exact scope again and
reconcile acceptance at its assigned SQLite owner.

Open a healthy handle and reconcile the original command/host idempotency receipt
or MCP work intent before proceeding. Do not translate that uncertainty into another
external dispatch. A recovered local receipt alone does **not** prove replicated
durability: returning an existing receipt may perform no write and no new replication
wait. For a deployment requiring synchronous redundancy, protected writes stop until
the required redundancy is restored, even when local receipt recovery succeeds.

The public receipt does not carry a per-commit replication attestation or an LSN-bound
durability proof. The host owns the required standby configuration and its continuity;
`synchronous_commit=on` alone does not require a standby when
`synchronous_standby_names` is empty. Administrative removal of that requirement can
also release existing waits without a warning. Warning handling does not certify
that policy, replica failover, or stale-worker safety. Actual primary/standby failover
and stale-worker qualification remain separate work. See
[PostgreSQL internals](runtime-internals.md#postgresql-layout-and-execution) for
layout and protocol boundaries.

## Register executable bytes

`Runtime::register_graph(context, bytes, attestations)` independently validates the
canonical envelope, identities, document, schemas, expressions, structure, and exact
native profile before consulting producer-trust policy. A signature does not bypass
structural verification. Policy verifies deployment-specific attestations; a digest
alone identifies content, not authorship.

Registration atomically stores immutable bytes under their fingerprint and detached
provenance separately. Equal bytes are idempotent; conflicting bytes under the same
identity fail integrity checks. Source maps, descriptions, signatures, and timestamps
do not enter executable meaning. Registration executes no nodes.

`Runtime::executable` authorizes inspection on every call, including cache hits.
Reloads independently re-admit saved bytes under the linked implementations. A zero
cache capacity disables caching; eviction has no execution-semantic significance.

## Start and select runs

`Runtime::start_run` takes authenticated context, a registered fingerprint, an
identifier-keyed map of `InputValue`, a required idempotency key, and optional
execution limits. Inline values and accepted artifact references are explicit
variants. JSON that resembles a reference is still ordinary inline data.

Admission rejects unknown/missing required inputs, validates actual values and
artifact integrity/access without coercion, freezes labels and manifests, evaluates
the root precondition, and commits root state, timers, usage, and receipt atomically.
Invalid inputs create no run. A valid input whose root precondition is false creates
a failed run with no child work. Registration and admission can be used without an
execution engine.

Launch `ExecutionEngine` inside an Actix system. For a request-scoped service, use:

```rust,ignore
let engine = ExecutionEngine::launch(
    runtime.clone(),
    ExecutionConfig {
        scope: ExecutionScope::Attached,
        ..ExecutionConfig::default()
    },
)?;
// After admission, attach exactly the durable run selected by this host request.
engine.attach_run(&run_id).await?;
```

This is an integration fragment; `runtime` is an `Arc<Runtime>` and `run_id` is an
existing `RunId`. The [API reference](executable-api.md) and runnable hosts show
complete configuration. `ExecutionScope::All` is the default and intentionally
supervises every eligible nonterminal run in the store.

Attached mode starts empty. Admission, inspection, and host-command notifications
never attach work. Unattached runs receive no ownership, recovery, deadline changes,
or dispatch. A new command for an unselected active run returns `E_FENCED`.
For a selected parked run the supervisor can acquire a fence on demand.
Attachment is idempotent and grants no policy authority or deadline reset.
`max_attached_runs` bounds the additive lifetime selection; terminal runs consume
no new entry, but completed prior attachments remain. `max_runs` separately bounds
concurrent coordinators. Restarting attached mode requires attaching again.

Only one live engine may attach to a given runtime. A duplicate launch returns
`E_PROFILE`. For a local handoff await `shutdown_and_confirm()` before
launching a replacement. Acknowledgement alone can leave workers running.

## Idempotency, time, and lifecycle

Host receipts are scoped by principal, method, and target. The request digest
includes all semantic arguments, not the lookup key. Repeat an identical request
to retrieve its receipt; changed arguments under the same key fail
`E_IDEMPOTENCY_CONFLICT`. Current authorization is checked on retries. Historical
receipts grant no artifact access and can survive unavailable old implementations.

`RuntimeConfig::idempotency_retention_ms` sets the run admission receipt
lifetime (positive, 24 hours by default). A start key may identify new work
after expiry. Reply and approval reconciliation looks up retained records
within the run; it does not apply the admission timer. A wait deadline limits
new answers, not lookup of an accepted command. Artifact retention is separate.
Trusted coordinator time is normalized against durable watermarks; wall-clock
rollback cannot revive expired requests. Run IDs are opaque and not reused after
failed reservations.

Use `Runtime::start_run_not_after` when the embedding service has already frozen
an absolute deadline. Build a `RunStartRequest` with `context`, `fingerprint`,
`inputs`, `idempotency_key`, and `limits`. Call
`runtime.start_run_not_after(request, deadline_ms)` and reuse the original epoch
milliseconds on every retry. For reconciliation, pass the same request and
`Some(deadline_ms)` for an absolute start or `None` for a relative start. The
runtime checks the bound under the admission lock and caps the original run and
root deadlines. `start_run_request_digest` lets a host freeze the exact request
identity. After a lost acknowledgment, `reconcile_run_start` only looks up the
original receipt; an empty result does not authorize another admission.

Execution uses immutable inputs, lazy reads, durable guard/binding decisions, and
fenced atomic acceptance. A scope settles all children before publishing outputs;
failed children may feed authored fallbacks. Task definition and wrapper contracts
both apply. Loop feedback and final-next checks persist across restart. See the
[language reference](../specs/htlk-ir-syntax-reference.md) for exact semantics.

## Answer waits and approve actions

The [typed input host](../tests/host_input_wait/contract.rs) runs a fixed,
provider-free graph. Supply the prompt as `InputValue::Inline`, never as source.
Save the authenticated context, graph fingerprint, typed inputs, limits, key
and absolute deadline before `start_run_not_after`. After a lost acknowledgement,
pass that same `RunStartRequest` and `Some(deadline)` to `reconcile_run_start`.
Attach only the intended run with `ExecutionScope::Attached`.

Match its fingerprint, root scope, invocation, wait ID, generation, purpose,
topic and expiry against your saved request before displaying or answering it.
Topics can recur across runs and generations. Authorize the caller independently.
An ordinary string reply cannot approve an external action.

For the original request bytes, select the artifact record on the owning run's
snapshot, then call `inspector.read_original_artifact(&context, &pin,
&selected.reference, max_bytes).await?`. Preserve the returned protection
alongside `bytes()`. The host can explicitly set `with_original_artifact_limit`
up to the codec ceiling. Old pins cannot defeat revocation, expiry or collection.
Handle `TooLarge`, `Expired` and `NotRetained` separately.

After losing a reply acknowledgement, call
`runtime.reconcile_reply(&caller, wait_id, value, key).await?` with the original
arguments. For approvals use `reconcile_approval` with the exact request digest
and decision. These reads need no engine. `None` means there is no retained
matching receipt; never infer either non-delivery or success from wait state.
Reconciliation checks current authority and the original principal, method,
wait, key and request digest. A different answer or decision under the same
key conflicts. Resubmission can return a matching accepted disposition even
under a different key; that does not establish a receipt for the new key.

### Metering and handoff

The example's `Meter` records the run, owner and fence for each grant. In a
durable host, reserve atomically against current ownership and settle once by
grant ID and original lease, including any overrun. Recover unsettled grants
before granting further capacity. Return `Ok(None)` only for known exhaustion,
and an error when accounting is uncertain. Install with
`runtime.with_processing_budget(meter)` before sharing the runtime.
With `pure_batch_steps` above one, each bounded pure batch spends one grant.
To keep child activation visible, a host can return true from
`ProcessingBudget::split_local_publication`. This permits up to four commits
inside the original step and time limits. A failed suffix leaves all earlier
commits durable. The default is false. With a batch bound of at least three,
a confirmed tool reply can have its release, normalization evidence and output
committed together after the response is independently durable. Dispatch and
retry keep their own boundaries.
The engine checks the same deadline before each decision and publication.
It settles elapsed time once for the batch, including discarded speculation.
Within a draft guard evaluation may reuse unchanged sibling bindings. Every
expression starts with empty artifact and fault caches and checks current
permissions. PostgreSQL can check the size and live retention of a value in
the same statement that reads the bytes. Expiry still requires a tombstone audit.
Recovery and external work remain separate. Dormant waits hold no grant. Active time includes
connection and dispatch; expiry prevents further work but cannot preempt
synchronous code or retract a request already sent.

An optional `ProcessingBudget::settle_and_reserve` future takes responsibility
for settlement after a confirmed local batch. Atomically settle the original
grant and reserve a fresh grant under the live fence and caps. Returning no
future retains separate settlement and scheduling. An error after submission
stops processing and requires host reconciliation. No ambiguous handoff is
retried. A worker yields after four grants or when a check between grants
finds that `batch_slice` (default 250 ms) has elapsed since the first grant.
Each grant retains its own deadline.

Reserve at least one millisecond per recovery or step. Bound both accounting
calls independently and avoid blocking: a parked command can await them inside
the supervisor or coordinator. Elapsed time excludes accounting. Invalid
allowances settle with zero work. HTLK does not automatically retry an
uncertain settlement. `Ok(None)` can fail the run with `E_BUDGET`; use a
provider error for a temporary refusal. A parked reply, approval or extension
needs a fresh recovery grant before application.

**Unreleased cancellation fix:** In 0.3.0 a parked cancellation can also
require a recovery grant. With the fix, keep the run in the engine's
execution scope and authorize `Authorization::CancelRun` independently. A
budget error blocks ordinary parked wakes, including replies and approvals.
`cancel_run` checks the parked run's durable evidence under a valid fence and
stops it without requesting a processing grant. It cannot repair damaged
history or replace an already committed timeout or budget failure.

Before relinquishing local execution, await `engine.shutdown_and_confirm()`.
A timeout leaves termination unconfirmed; retry the wait. Close independently
owned transports and storage separately. Confirmation does not transfer a
durable lease: a successor may need to wait for release or expiry before it
can acquire a higher fence. Recompile new native graphs after implementation changes. For historical
execution use a compatible retained verifier; inspecting stored bytes never
upgrades the executable identity.

### Submit an answer or decision

Input waits expose addressed requests with topic, request artifact, response type,
deadline, and trusted authority/version. The topic helps routing. The frozen
requester, current policy, authenticated responder, and wait ID govern acceptance.
`submit_reply` validates purpose/type/deadline before an atomic reply/receipt commit.
The node still has to pass its postcondition before output publication.

Reply and approval labels are trusted policy outputs, persisted with the accepted
disposition and retained by subsequent boundaries. Duplicate accepted replies can
return historical receipts after expiry or completion. New replies cannot resolve
closed, expired, cancelled, or approval-purpose waits. Input expiry is
`E_WAIT_EXPIRED`; approval denial/expiry is `E_APPROVAL_DENIED`.

`submit_approval` is a separate exact-action API binding operation, frozen arguments,
principal, invocation, request digest, generation, policy, and expiry. A typed reply
does not authorize a tool. The [MCP guide](mcp-guide.md#approval-generations) explains
renewal and dispatch ordering.

## Extend a running workflow

Compile new work, join it with the retained canonical document using pinned
catalogs, register the composition, then call `extend_run` with an `ExtensionRequest`.
It supplies the expected active fingerprint, composed fingerprint, public inputs,
and optional `CloseWait`. A stale expected fingerprint fails
`E_EXTENSION_CONFLICT`; a nonadditive shape fails `E_EXTENSION`.

The runtime independently verifies both executables, identical profiles and exact
preserved closure. The new root contains two ordinary scopes with true wrapper/root
contracts/guards, empty local limits, and unique unconditional boundary bindings.
Either operand can be preserved. Existing values, labels, optional absence, origin,
IDs, checkpoints, deadlines, approvals, attempts, and artifacts remain unchanged.
Old inputs may inherit through explicitly mapped renamed composed ports; new values
receive ordinary validation. New work cannot become an old prerequisite or narrow
already-admitted ceilings.

Usage and outstanding reservations are adopted into new ancestors, not replenished.
An already-sent response releases all adopted capacity without a second dispatch.
Installation races with cancellation/finalization through transactional revisions.

Put a typed planning wait on a required completion path to keep the run open.
`CloseWait { wait_id, value, idempotency_key }` installs the extension and accepts
that reply, with both receipts, journal, and outbox, in one transaction. Invalid
compilation or installation leaves the wait unchanged until its original deadline.
A terminal run cannot extend; an identical historical installation may return its receipt.

## Inspect results and retain source metadata

For an authored graph, enable [workflow inspection](workflow-inspection.md) on
the runtime before launch. The application supplies both the Inspector policy
and a conservative classification for each permitted workflow operation.

Use `inspect_run`, `inspect_node`, and `inspect_graph` for authorized logical views.
They expose scope/definition/origin identities, frozen manifests, status, waits,
usage, bindings, guard causes, protected diagnostics, and delivery-aware attempts.
They exclude raw unvalidated proposals; [MCP evidence](mcp-guide.md#protected-evidence)
has a separate authorized API. IDs never grant value access.

`Runtime::inspect_history` pages bounded summaries rather than private journal payloads.
Readers verify stable committed sequences; concurrent mutation can return retryable
`E_FENCED`. `blocked` reflects a completed eligibility scan at an unchanged sequence
before the next timer, not a guess from pending-node reasons.

### Pinned history without an engine

Use `htlk_runtime::inspection::Inspector` for active, completed or self-inspection
without constructing `Runtime`, `ExecutionEngine` or `NativeRegistry`. Give it a
`Store` and your current `InspectionPolicy`. The application establishes
`InspectionContext` from its authenticated `HostContext`; supply an executing run
only from trusted host context to enable `RunSelector::Caller`. Explicit run IDs
use the same policy hooks. A run does not gain access merely by inspecting itself.

1. Implement separate `discover`, `structure` and `content` decisions using your
   own identity/grant system. Hooks receive the original recorded protection;
   they may inspect selected raw records/events as trusted policy inputs. Empty
   labels do not mean public content. Every operation and page rechecks decisions.
2. Start `list_runs` with `InspectionRunFilter` and `PageRequest::new(limit)`, or
   `open_snapshot` for a known run. A first listing captures a position; subsequent
   query cursors retain it. Filters select historical status, fingerprint, exact
   run ID and inclusive authoritative-time bounds.
3. Use `list_entities`, `select`, `inspect_entity` and `follow_relations` to navigate
   allowlisted structure. `AuthoredDataflow` shows a potential endpoint;
   `SelectedArtifact` shows the recorded choice. Reusable definitions, iterations,
   use sites and extensions retain their original canonical identities. Definition
   navigation does not produce analyzed dependency results.
   `ExecutionParent` follows immediate recorded ownership: response to its matching
   attempt, then attempt to invocation. Both targets are resolved at the same pin
   and checked against current discovery and structure policy. Attempt status shows
   its recorded dispatch stage; an accepted wait retains the `accepted` status.
4. Use `read_history` for bounded event summaries at the snapshot's committed upper
   bound. Full headers, definitions, records, raw journal writes and embedded values
    require `read_content(..., ContentKind::Payload, max_bytes)`. For a decoded
    artifact use `ContentKind::ArtifactValue`; for exact stored bytes use
    `read_original_artifact`. Content permission is independent of structure.
5. Follow `Page::next` even when `items` is empty. A query cursor is valid only for
   its original store, pin and selectors; start a new query after `refresh_snapshot`.
   Refresh returns a new snapshot and leaves the old one intact. A metadata limit
   error asks for a smaller candidate page rather than silently dropping results.

Snapshots pin headers, runtime records (including recorded MCP observations),
artifact metadata/expiry and journal bounds. They use actual commit positions,
not wall-clock times or arbitrary journal prefixes. Mutable MCP adjunct/evidence
tables and source attachment inventories are excluded. Immutable graph bytes can
be resolved by fingerprint without loading their original native implementations;
source reports remain separately immutable by digest. Do not label a separate latest
MCP/source inventory read as part of a historical snapshot.

`Reference`, `Cursor` and `ChangeCursor` support bounded versioned byte conversion
without serde; applications can add their own transport encoding. Decode is not
authorization. `resolve_reference` restores the original pin under current grants;
`resolve_position` rejects a foreign namespace. Cross-run artifact navigation also
checks the producing run. Keep original protection when presenting selected content.

`ContentResult::Unavailable` distinguishes `Expired`, `NotRetained` and `TooLarge`.
An old pin does not hold bytes: current expiry still applies, and content is never
truncated or regenerated. A policy refusal is `InspectionError::Denied`, not missing
content. `StoreOptions::inspection_page_size` and `StoreConfig::max_page_size` default
to 4096 entries, with a deployment ceiling of 65535. `inspection_content_bytes`
defaults to 64 MiB, subject to the store codec ceiling.
Token conversion defaults to 16 KiB within caller limits. Use `encode_with_limits`
and `decode_with_limits` with an explicit token codec budget to override that cap.

Use `read_changes` with your own `ChangeCursor` to maintain an application index.
For an index on one run and family, use `read_record_changes` with a dedicated
cursor. The scan limit still counts unrelated and denied entries. Only matching
entries require historical snapshots, discovery and structural authorization.
An inspector and its clones can retain one checked canonical document for
envelopes up to 1 MiB and up to 64 authored identities. Every lookup compares
the current stored envelope bytes and checks the instance digest. Permissions,
links and historical records are always selected again.
Each call captures a fresh upper bound unless you supply `through`; persist the
returned cursor even if no entries were visible. Consumers do not acknowledge or
consume each other's changes, and outbox delivery does not affect this feed. Your
application owns search, summaries, sharing, tenant/agent isolation and experience
reuse. MCP hosting belongs in the separate private `htlk-mcp` sibling, which is not
a workspace member or a native executable operation.

The [checked API example](executable-api.md#inspect-pinned-runtime-history) demonstrates
policy, history continuations, restored references and refresh. The
[runtime contract](../specs/runtime-spec.md#151-read-only-historical-inspection)
defines the exact boundaries. Historical playback issues no execution commands.

### Detached sources and accepted values

`SourceSidecar` attaches exact source origins, UTF-8 spans, declarations and
descriptions outside executable identity. `attach_source` validates targets and
applies current policy/labels. Several origins can describe one deduplicated target.
`inspect_sources` pages authorized reports; `inherit_sources` copies only
byte-equivalent targets while retaining old protection. Generated wrappers use
synthetic origins. These reports do not alter committed errors or authorize execution.

Accepted values are read with `read_artifact`: authorize metadata first, then verify
canonical bytes and raw/typed/provenance identities. Type narrowing never rewrites
the source artifact. Content bytes can be shared by distinct producers.

## Recover, stop, and collect

Recovery acquires fenced ownership, re-admits every exact origin, and verifies
manifests, hashes, artifacts, waits, checkpoints, and reservations before resuming.
Prepared operations still need ordinary dispatch checks; ambiguous sends need trusted
replay/deduplication and authored retry or fail `E_EFFECT_UNCERTAIN`. Recorded responses
resume local validation without recalling providers. Process-local browser/sandbox
sessions do not survive restart as durable external handles.

`ReplayState::begin/apply` reconstructs journal decisions without execution or MCP
capabilities. It is separate from recovery, which can resume work.

`cancel_run` commits descendant stops and a receipt; it preserves prior terminal
outcomes. Terminal cancellation records an idempotent no-op. `engine.shutdown()`
acknowledges a local stop request; it does not cancel the run. Use
`shutdown_and_confirm()` to wait for local workers to terminate.
Cross-process forwarding of active commands belongs to the embedding application.
After stopping execution, await native adapter shutdown to acknowledge transport cleanup.

`audit_retention_ms` promises a minimum completion audit window at least as long as
idempotency retention. A shorter later configuration cannot reduce a saved promise.
`expire_artifact` returns Protected or an immutable expiry timestamp only after the
producing run is terminal, the window elapsed, and authoritative references permit it.
Time passing alone does not expire a value. Expiry records a final tombstone.

`collect_garbage` uses bounded pages and trusted housekeeping authorization. Shared
bytes stay while any unexpired artifact protects them; collection preserves metadata,
producer uniqueness, labels, tombstones, and journal history. Expired reads return
`E_RETENTION_EXPIRED`; missing/corrupt retained bytes return `E_DIGEST`. Reappearing
bytes cannot revive an expired artifact ID.
