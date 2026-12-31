# Changelog

User-visible changes and compatibility boundaries are recorded here, following
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Checkpoint pagination seeks from the last returned record. Each split
  SQLite execution worker uses a 16 MiB page cache target shared by its
  runs, with WAL and full synchronous commits unchanged.

- Reuse exact library declarations and successful literal checks within an
  analysis session. Short regular expressions can share the existing draft
  memory allowance. Evaluation charges and executable limits are unchanged.

- Batched execution can settle a previously opened child or loop body after
  its final node completes separately. Scheduling scans only unfinished waits
  and invocations for blockers. Recovery still checks the complete history
  and can reuse admitted node digests under the same lease and limits. The
  source-derived native identity changes. Regenerate executables.

- SQLite execution owners use stable prepared statement plans on creation and
  reopen so that changing a checkpoint family does not force recompilation.
  Schema invalidation, WAL synchronization and transaction boundaries are unchanged.

- `cbor::encoded_len` and `JsonDocument::encoded_len` measure canonical
  representations for evaluation accounting without building a throwaway CBOR
  output or parsing JSON solely to discard it. Lowering shares immutable tables
  and reuses bounded type sizes without reducing work or byte charges.

- `Runtime::inspect_mcp_binding` resolves a single invocation's historical binding
  under current node and graph permissions. Split runtimes can reuse local
  verification for an identical management envelope while pinning it durably
  before execution. Both forms of verification share the configured cache bound.

- Inspect one open wait at an expected sequence and project authorized
  historical changes for one run and record family using a feed cursor.
- Hosts can implement `ProcessingBudget::settle_and_reserve` to account for
  consecutive local batches under one atomic handoff.
- Historical inspection can return the stable page ordinal with an exact record.
  Hosts can publish a selected output while the ordered history scan continues.
- `Runtime::with_tuning` sets inspection and extension attempt counts, the
  batch step ceiling, scheduling slice and guard index allowance.
- Split execution and management stores accept independent `StoreOptions`
  on initialization and reopen. `SqliteOptions` controls prepared statement reuse.
  Both execution backends support an explicit MCP callback ancestry budget.
- `DataStore` opens a dedicated SQLite or PostgreSQL management database, separate from
  execution journals, artifacts and ownership.
- `ExecutionStore` binds one SQLite database to a runtime and its management
  namespace. Accepted runs recover using local executable pins.
- Split runtimes sharing a data store route matching start scopes to one
  execution owner; retries still check the original local receipt.
- Hosts can publish bounded, replayable run summaries to management without
  consuming execution outbox notices or exposing inputs and outputs.

### Changed

- Hosts can opt into up to 64 local decisions per batch, subject to the
  configured ceiling and scheduling slice. Larger commits split notices across
  outbox rows of at most eight. Guard lookup costs count toward the draft budget.
- Resident SQLite recovery reuses checks of byte-identical artifact metadata
  and values within one lease. Every recovery still reads and hashes the
  stored bytes and validates authority, expiry, evidence and producer slots.
- Authorized MCP evidence reconstruction can borrow a live verified graph
  after reading the exact local pin under the same registry and limits.
  The hint cannot admit, dispatch or restart an execution.
- Raised default compiler, codec, regex, extraction, inference and native MCP
  client budgets. New default extraction and inference policies have new
  identities. Recompile new admissions; existing histories need their original
  compatible native implementations.
- Raised runtime cache and scheduler defaults, including 32 MiB working
  and draft budgets. Single-step publication remains the default.
- Store queues and read pages default to 4096 entries, with up to 64 MiB of
  inspection content within codec limits. Recompile for the new native identity.
- Opt-in pure batches can now consume dependent results in a bounded
  private working set before atomic publication.
- Pure scope setup and completion may share a publication with local
  decisions. A terminal result is always the last decision in its batch.
- SQLite workers reuse bounded prepared statements across transactions.
- Split runtimes reject executable pins above the local recovery limit and
  check the management registration on extension even after a cache hit.
- Metered execution advertises a blocked wait only after the coordinator
  has arranged wake-up checks or parked the run.
- CI runs quality checks and coverage backends in parallel. Mutation testing
  targets 12 mutants per shard and runs up to eight shards concurrently.

- Check repeated regular expressions and built-in signature sizes within bounded
  local analyses and drafts while charging every use. Resolve a pinned PostgreSQL
  record and validate the live namespace in one statement snapshot.

- Validate accepted PostgreSQL artifacts in bounded pages under the existing
  recovery fence. Missing evidence takes the original per-artifact check.
  Only recovery can restore missing derived producer slots.

- Expose an authorized run outcome for callers that need root results without
  building historical decision views. Verify the same labels and wait permissions.
  Reuse immutable analysis inputs and the exact envelope within compilation.

- Combined PostgreSQL layout 8 stores a generated digest of the exact graph
  envelope for bounded inspection. Existing layouts require their matching
  runtime. No upgrades in place. The split management layout remains at 1.

- Carry bounded scheduling metadata across a confirmed adjacent tool response
  or resident customer reply. Keep the projection unavailable during external
  work and validate the journal position before using it again.

- Allow trusted hosts to receive bounded wakeups after an execution opens a
  wait or commits a terminal outcome. Inspection and recovery are unchanged.

- Update only changed sibling outcomes and influence while evaluating guards
  in one draft. Read retained PostgreSQL bytes and their live retention
  status in one statement. Tombstone audits still use a complete snapshot.

- Publish dependent PostgreSQL outputs in ordered groups. Preserve journal
  entries when committing the local tail of confirmed tool calls together.
  Hosts may opt into separate child visibility commits within one bounded
  grant. The native fingerprint changes and requires recompilation.

- Check PostgreSQL artifact lineage in a single projection after reading
  canonical metadata. Allow existing stores to open concurrently with writers
  on independent runs. Initialization still takes the exclusive schema lock.

- Reuse verified scope plans within a source compilation and decoded graph
  metadata across exact envelope reads. Bound repeated JSON, regex and
  PostgreSQL translation work. Refresh the native implementation fingerprint.
  Hosts must recompile source for this runtime.

- Allow local scheduling after a child opens while keeping active and final
  scope states separately inspectable. Reduce PostgreSQL round trips for
  point reads and retained content. Reuse shipped library bindings at one
  additional exact host codec configuration.

- Reuse fixed analyzer and core source contributions and the shipped standard
  bindings at default limits. Registry conflicts, budgets, linked policies and
  executable admission are checked independently for each caller.
- Scheduler visits share immutable scope definitions and skip copying completed
  scope payloads. Final results remain available to parents and inspection.
- Use indexed probes for bounded PostgreSQL checkpoint and projection groups.
  Read-only operations release the snapshot with a confirmed rollback. Writers
  still use the separate commit fence. A historical record lookup retrieves
  the ordinal and pinned revision together.
- Historical inspection reuses one checked executable and up to 64 authored
  identities per inspector after comparing the exact current envelope bytes.
  Snapshot records and permissions remain live checks.
- Coalesce ordinary PostgreSQL checkpoint writes within a local commit.
  A bounded local batch can continue after a child closes while preserving
  separate visible opening and settlement. Warm recovery can reuse validated
  input manifests and still checks their evidence under the current lease.
- Keep bounded scheduling records across confirmed pure batches. Drop cached
  records and guard misses on a sequence gap. Recovery verifies accepted values
  in read snapshots and repairs only missing or stale producer slots.
  PostgreSQL uses fewer round trips for cursor reads and live artifact checks.
  Recompile new admissions against the updated source-pinned native identity.

- Allow metered execution to opt into batches of up to 64 pure decisions,
  including dependent calculations and local scope setup, under one grant.
  The default remains one.
  PostgreSQL can insert the journal entries together. Warm replies can reuse
  input type checks within one lease. Recompile new admissions against the
  updated source-pinned native identity.

- Clarified processing callback execution contexts. The rustdoc correction
  changes the source-pinned native identity; recompile new admissions.
- Updated worker and batch future pinning for Rust 1.101. These source changes
  update the native identity; recompile new admissions.

### Fixed

- Commit tool normalization before evaluating any authored postcondition.
  A worker killed inside a predicate can recover the original evidence
  without sending the request again.
- Prevent a lazy artifact read from parking an execution worker indefinitely
  when its Tokio cooperative scheduling budget runs out. The processing
  grant, access policy and database deadlines are unchanged.
- Source inheritance follows the registration database's page limit when
  management and execution use different bounds.
- Authorized cancellation of parked runs verifies durable evidence under a
  fenced lease without reserving processing time or resuming execution.
  Metered waits with provider state retain their fence without polling for
  grants. Recompile new admissions for the changed native profile.

## [0.3.0] - 2026-12-20

Upgrading from 0.1.0 requires new native executables and compatible storage
(SQLite layout 20 or PostgreSQL layout 7). Intermediate layouts below describe
development history. Preserve old stores and matching implementations for
existing runs. The source and executable format labels remain `0.1`.

### Security

- Reject nonfinal or contradictory stored host receipts before replay.

- Reject empty MCP interaction identities during run recovery and require
  each history page to advance past the previous identity.
- Reject checkpoint pages with repeated or non-advancing record IDs before
  recovery can consume an ambiguous cursor.
- Reject remote MCP task updates that would save a terminal status and a
  contradictory tool result in the same transaction.
- Recheck the original work generation when restoring an MCP receiver task
  from a saved callback reply.
- Verify checkpoint digests before artifact expiry and garbage collection so
  corrupted records cannot shorten the saved audit window or authorize deletion.
- Keep related MCP callbacks within the task's recorded deadline and protection
  even when the host clock advances during admission.
- Reject remote MCP task associations when the lookup ID disagrees with the
  saved task or the original acceptance no longer passes creation checks.

- Include reservation and commit time in the MCP dispatch timeout so that a
  response to cancellation cannot use a fresh attempt budget.

- Verify outstanding MCP callback reservations against the run, invocation and
  scope budgets before recovery or release of concurrency.

- Recheck saved MCP host claims against the admitted interaction and request
  before native dispatch and work inspection.

- Reject conflicting URL consent records for MCP callbacks. Only the saved
  callback reply can establish consent, including after a restart.

- Update the native profile to use serde 1.0.230 and serde_json 1.0.157,
  addressing RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659.
  Recompile native executables for the updated implementation identity.

### Added

- Author `inspect.*` nodes for authorized self and cross-run inspection, pinned
  history, provenance, protected content, verified artifact bytes and independent
  change pages. Enable them with `Runtime::with_inspection_policy`; native
  workflows need no MCP configuration. Recompile for the new native profile.

- Demonstrate attached, typed input waits across store reopen and lost
  acknowledgements using the public host API.

- Meter active recovery and graph steps with host-reserved processing grants.
  Metered engines require single-step batches and bound MCP dispatch while
  retaining received evidence. Resuming a parked run reserves separately for
  recovery, including recovery triggered by a host command.

- Await local execution worker termination with `shutdown_and_confirm`.

- Reconcile exact retained reply and approval receipts without starting an
  engine or resubmitting the command.

- Read verified original artifact bytes under current inspection permissions
  and retention. Recompile new native graphs for the updated runtime profile.

- Share local and CI checks for crate boundaries, tracked file hygiene and
  Rust lint exceptions. Report design and churn hotspots for review.

- Inspect prompt placeholders through `htlk.template`. Standard fallback calls
  skip unselected expressions, including their input reads.

- Compare SemVer precedence and reduce numeric samples using `htlk.version`
  and `htlk.stats`.

- Encode and inspect bytes and compute prefixed SHA-256 and SHA-512 digests
  through `htlk.encoding`, `htlk.bytes` and `htlk.digest`.

- Inspect URIs, network addresses and slash-separated paths without I/O through
  `htlk.uri`, `htlk.net` and `htlk.path`.

- Validate formats and calculate UTC timestamps and fixed durations from explicit
  values with `htlk.format`, `htlk.time` and `htlk.duration`.

- Inspect terminal outcomes and graph-visible failures with `htlk.execution`
  and `htlk.error`.

- Select extended `htlk.mcp-content` version 2 and `htlk.mcp-validation` through
  the standard catalog. The original version 1 entry point remains available.

- Use `htlk.json` for strict parsing, pointers and patches, and `htlk.schema`
  for validation and diagnostics at already admitted retrieval roots.

- Transform sets and maps with stable member and key order through `htlk.set`
  and `htlk.map`.

- Process Unicode text and pinned patterns with `htlk.text` and `htlk.regex`.

- Evaluate checked arithmetic and explicit scalar conversions with `htlk.math`
  and `htlk.convert`.

- Combine Boolean thresholds, structural comparisons, presence and representation
  checks through `htlk.logic`, `htlk.compare`, `htlk.presence` and `htlk.type`.

- Use `htlk.list` for immutable accumulation, indexing, sorting, filtering and
  mapping through checked static callbacks.

- Select the pinned standard namespace with `functions.standard()` using
  `Compiler::standard_bundle_digest()`; only reached manifests enter executables.

- Link individual, selected or all shipped function libraries atomically through
  `NativeRegistry`. This changes the source-pinned native profile; recompile graphs.

- Discover exact shipped manifests through `StandardLibraryCatalog` for compiler configuration.

- Declare pinned function libraries with `function_library` and `functions.library`.
  Existing `predicate_library` declarations produce the same executable.

- Expose per-instance Rust settings for compiler MCP retry defaults, runtime
  and scheduling budgets, storage, inspection, MCP sessions and authentication.
  Existing configuration literals and defaults are preserved.
  Native implementation identities changed.

- CI aggregates library quality checks and enforces per-crate coverage, structural
  limits, compatibility checks and security analysis before release.
- Hosts can freeze an absolute run admission deadline and reconcile an original
  admission receipt without creating work.
- Authorized successor hosts can submit a durably saved MCP response for the
  original graph attempt under a current fence, without another provider call.
- Opt-in bounded pure-eval batching. Logical decisions remain in the journal;
  one inspection pin represents the batch's committed state.
- Opt-in batching also groups ready guards, admissions and skips across sibling
  nodes without grouping external operations into those transactions.
- Per-connection write-operation and affected-row counters for performance campaigns.
- Repeatable release-mode performance campaigns for durable SQLite and PostgreSQL,
  with raw timing samples and correctness checks under load.
- A PostgreSQL capacity sweep compares independent HTLK processes on one schema,
  multiple schemas, and separate primaries, with per-partition backlog and latency
  targets and optional PostgreSQL wait sampling.

### Changed

- **Breaking:** Exhaustive matches on `htlk_executable::Operation` must handle
  `Inspect(InspectionQuery)`. Workflow inspection requires explicit host opt-in.

- Pin `mime` to 0.3.18 for compatibility with hosts requiring that patch.

- Consume input labels directly in the security-label merge loop, preserving
  canonical order and charging shared labels only once.
- Distribute mutation testing across CI jobs and verify every planned candidate
  exactly once before applying the workspace mutation score.
- **Breaking:** `McpReceivedTaskLimits::new` takes `McpReceivedTaskTiming`.
  Receiver creation, listing, acceptance delivery and input updates take
  `McpReceiverSession` after the owner.
- **Breaking:** Remote task claims, acceptance, updates and error records
  take `McpRemoteTaskAddress` after the owner. `SqliteStore::claim_mcp_remote_task`
  also takes `McpRemoteTaskIntent` followed by the observed time.
- **Breaking:** `SqliteStore::track_mcp_url_callback` takes `McpUrlCallback`,
  `record_mcp_url_required_error` takes `McpUrlFailure`, and
  `submit_mcp_url_consent` takes `McpUrlAddress` and `McpUrlSubmission`.
- **Breaking:** `SqliteStore::restore_mcp_subscription` takes
  `McpSubscriptionRestore` for the subscription and both session identities.
- **Breaking:** `SqliteStore::complete_mcp_work` and `submit_mcp_reply`
  take `McpReplySubmission`; `retain_mcp_late_reply` takes `McpLateEvidence`.
- **Breaking:** `SqliteStore::receive_mcp_interaction` and
  `receive_run_mcp_interaction` now take `McpInteractionIngress` after the
  owner and, for run callbacks, the operation origin.
- **Breaking:** `McpInteractionHost::respond` and `respond_url` now take
  `McpInteractionResponse` in place of the final three arguments: request digest,
  result document and idempotency key.
- **Breaking:** `Runtime::start_run_not_after` and
  `Runtime::reconcile_run_start` take `RunStartRequest` followed by the deadline.
  The deadline remains mandatory for absolute starts and optional for reconciliation.
- **Breaking:** `htlk_analyzer::verify_scope_graph` takes a
  `ScopeGraphRequest` instead of seven positional arguments. The request
  names the scope, role, termination expression, libraries, templates,
  schemas, and limits.

- PostgreSQL publishes changed inspection records in ordered batches within the
  authoritative transaction, reducing SQL calls under the inspection clock.
  Capacity reports include publication timing and statement counts. Native
  implementation identities change; the storage layout is unchanged.
- Refresh the Cargo dependencies, including the pinned native engines. Native
  implementation identities and executable fingerprints change.
- Idle execution discovery uses local wake hints, stored eligibility times and
  bounded reconciliation on both database backends. Native identities change.
- Active execution uses independent deadline and lease timers, reuses deadline
  observations at the same committed sequence, and batches cold checkpoint reads.
- Run admission, node completion, and extension acceptance store new local artifact
  bytes in the transaction that publishes their metadata.
- Pure batch command receipts are looked up by exact command identity in the
  journal without maintaining a duplicate receipt row.
- Historical record versions share their rows with inspection feed changes.
  Point-in-time reads and independently resumable feeds retain their semantics.
- Pure batches store outbox notices as bounded sequence ranges with independent
  acknowledgments. The compact layouts require a fresh SQLite layout 20 or
  PostgreSQL layout 7 store; older layouts are rejected without alteration.
- Pure decision batches update the run sequence once and insert command receipts
  and outbox notices together while retaining one receipt and notice per decision.
- Inspection publication reuses existing run and record ordinals without
  attempting another insertion, and publishes only the final record version per
  physical commit.
- PostgreSQL per-run advisory locks keep receipt-only retries from generating WAL
  or waiting for a new synchronous replication acknowledgment.
- Current and historical records share immutable checkpoint payloads, and
  historical projections publish once per physical commit. This changes native
  identities and requires SQLite layout 17 or PostgreSQL layout 4.
- Scheduling time probes and host receipt lookups are read-only. Run-ID
  allocation reserves durable blocks, and execution commits normalize time in
  the accepting transaction.
- PostgreSQL scheduling and historical reads use ungated repeatable-read snapshots.
  Ordinary single-run writes coordinate on the run row and order publication at
  the inspection clock. Hosts can route independent SQLite or PostgreSQL stores
  with per-store inspection positions.
- Quiescent runs without MCP attempt state park durably and release their active
  slot. Host commands reacquire parked runs under a higher fence; indexed deadlines
  wake them without per-run polling. Requires SQLite schema 16 or PostgreSQL layout 3.
- Active coordinators reuse a bounded committed working set on both backends.
  Successive decisions refresh changed checkpoint metadata, defer known pending
  unconditional dependencies, and recheck the observed journal sequence at commit.
- The SQLite layout uses indexed artifact-expiry and running-run lookups (schema
  15). Both backends read the first scheduling page with the header and advisory
  clock in one storage operation. Native implementation identities change.
- Historical runtime inspection uses committed version projections on both backends:
  SQLite schema 14 and PostgreSQL layout 2 reject older stores without migration or
  deletion. Native implementation identities and executable fingerprints change.
- Storage workers admit at most 256 queued operations per shared connection handle.
- Runtime and durable MCP persistence accept the backend-neutral `Store` handle.
  `SqliteStore` remains a source-compatible name for the SQLite constructors.
  Native implementation identities and executable fingerprints change.
- The facade forwards `sqlite` (default) and `postgres` Cargo features; PostgreSQL-only
  builds omit bundled SQLite. Pure evaluators can be built without either backend.
- CI enforces per-crate coverage thresholds. Suggested baseline adjustments
  are advisory; complete instrumented suites and report artifacts are required.

### Fixed

- Preserve quoted literals when translating PostgreSQL aggregate queries and
  cast each complete sum without rescanning generated SQL.
- Retain protected late MCP replies when a runtime caller times out after
  the client queues the reply but before the caller consumes it.
- Reject inconsistent subscription claims so an unsent operation cannot
  establish an acknowledged subscription or cancellation.
- Reject contradictory MCP success and failure evidence during recovery, while
  preserving the original failure behind an uncertain delivery.
- Preserve the original MCP discovery failure when the coordinator renews its
  lease during negotiation, avoiding a second lookup on a closed session.
- Preserve the original MCP request's progress token when another creation
  reply reuses its task ID and fails registration.
- Preserve MCP bearer challenge parameters across repeated `WWW-Authenticate`
  fields. Reject orphaned parameters and duplicates across field boundaries.
- Include Rust test modules under `src/` in patch coverage evidence and combine
  executions of the same source through different relative import paths.
- Run extensions retry stale accounting snapshots when an in-flight MCP response
  releases a reservation, preserving spent calls and atomic wait closure.
- MCP client shutdown waits for bounded transport cleanup even when a cancelled
  session has already been removed from the session lookup registry.
- The interactive guide retries transient inspection conflicts while waiting for
  a run to finish or open a request, instead of failing an otherwise valid lesson.
- PostgreSQL COMMIT warnings, including cancellation of a synchronous replication
  wait, return `StoreError::CommitUnknown` and invalidate the connection instead of
  issuing an ordinary success receipt. Initialization/opening use the same guarded
  completion. Original identities and receipts remain available for reconciliation;
  a recovered local receipt does not prove replicated durability. Native identities
  and executable fingerprints change.
- Pinned inspection reports MCP attempt dispatch stages and accepted waits, and
  follows response ownership through the matching historical attempt to its
  invocation, with current endpoint policy checks and no content reads.
- Bundled SQLite uses the patched 3.54 engine line through pinned rusqlite 0.41.1,
  fixing RUSTSEC-2026-0459 / CVE-2026-119375. A private asynchronous connection
  worker preserves transactional store behavior without depending on an affected
  tokio-rusqlite release. Public embedding APIs and the private store schema are
  unchanged; native implementation identities and executable fingerprints change.
- The native MCP catalog-browser example accepts an explicit bounded startup timeout
  for slower real servers while retaining separate catalog/subscription budgets.
- MCP work inspection authorizes evidence and protection from one consistent
  snapshot. Reconciled sampling recovery uses the exact selected late result,
  labels and usage without changing the original callback reply or redispatching work.
- Task result-retrieval RPC errors remain separate protected observations instead
  of becoming final operation results or releasing uncertain graph reservations.
- Retired native MCP transports release session capacity. Bounded, non-evicting
  owner-generation fences reject stale opens after reclamation; active run failures
  remain sticky until their original lifetime ends.
- MCP recovery validates admitted interaction history incrementally instead of
  rejecting a valid run whose lifetime history exceeds one document's byte ceiling.

### Added — storage and MCP

- Read-only `Inspector` supports active, completed and host-established caller runs
  without an engine or native registry: pinned snapshots, typed authored/recorded
  relations, bounded history and independent changes, transportable references,
  and separately authorized selected content with explicit expiry. Applications
  supply current discovery, structure and content policy; references grant no access.
- The MCP catalog browser accepts `--postgres-env`, `--postgres-schema`, and
  `--postgres-mode initialize|open` for host-owned durable PostgreSQL configuration.
  Initialization and reopen are exercised against independent no-content-call peers.
- Optional native PostgreSQL storage supports fenced run transactions, immutable
  registration, command/host receipts, journals and outbox recovery. Exact opaque
  identities, including long strings and NUL, retain their bytewise semantics.
  Artifact publication, retention/collection, live extension, and saved-checkpoint
  recovery preserve the same transactional invariants across both backends.
  Durable MCP sessions, callback accounting, URL consent, subscriptions, received
  tasks, remote tasks, and protected late evidence use the selected store as well.
  Whole-handshake/protocol deadlines, server-side field bounds, exact layout
  compatibility, and observed-commit/lost-ack recovery are independently exercised.
  Known transaction rollback keeps connections reusable; uncertain commits require
  reopening and reconciling the original receipt. SQLite remains the default.
- Accounted MCP host work now has a stable single-operation claim and a native child
  RPC wrapper bound to the actual callback session, ancestor reservation, deadline
  and cancellation. Protected routing/native outcome evidence and known sampling
  results survive callback interruption and reopen without model redispatch.
  Combined sampling tools/context has explicit service dispatch; duplicate tool
  declarations and unresolved tool schemas fail before host work.
- The MCP I/O owner sends absolute-deadline cancellation hints, poisons ambiguous
  run sessions independently of dropped caller futures, and retains abandoned
  correlated outcomes as protected late evidence.
- Typed, pinned MCP resource/catalog/logging notifications expose capability gates,
  URI subscription state, and explicit ignored dispositions without automatic reads.
  Installed roots providers support bounded roots-change notifications. Progress
  preserves actual request/token identity and task lifetime, enforces monotonic work
  and totals, and supports expiring host callback reporters without extending deadlines.
- Experimental MCP tasks now execute in both directions: bounded tool task creation,
  polling/results/list/cancel, and durable deferred sampling/elicitation on independent
  control capacity. Task-required graph tools use explicit frozen deployment policy;
  accepted IDs resolve later callbacks to their actual accounted attempts. Creation
  intent prevents blind recreation after a lost ACK, while task cancellation preserves
  uncertain underlying work and replayable receipts. SQLite schema 13 rejects older stores.
- Durable MCP URL elicitation now connects callback consent, URL-required errors,
  and scoped completion notifications to authenticated host inspection/reply APIs.
  Unknown/duplicate completions are ignored; addressed events contain opaque IDs.
  Original RPC errors and delivery remain intact when URL admission fails, and
  neither consent nor completion fetches a URL or retries work. Streamable HTTP
  drains complete trailing SSE frames in the received response chunk. Private
  SQLite schema 12 deliberately rejects earlier stores.
- Native MCP HTTP credential providers bind exact server/resource/principal and run
  on every POST, GET/resumption and DELETE. Bounded OAuth/OIDC discovery, PKCE S256,
  pre-registration, resource indicators, refresh rotation and scope challenges are
  implemented with host-controlled navigation and secret persistence. Protected
  structured authentication concerns survive failed initialization; credentials
  never automatically replay operations. Optional CIMD, dynamic registration and
  independently versioned authorization extensions are explicitly assessed/deferred.
- Bounded MCP tool, prompt, resource, and template catalog browsing, capability-gated
  completion/logging utilities, and four-inventory stdio discovery without content
  acquisition. Durable host subscriptions share consumer intent, fence acknowledgements,
  preserve uncertain sends, and require explicit restoration across observable epoch
  gaps. Private SQLite schema 11 deliberately rejects earlier stores.
- Run-owned MCP callbacks carry runtime-established invocation/attempt origins and
  atomically charge every containing scope and wrapper before dispatch. Callback
  results preserve ancestor protection and uncertainty through the run journal.
- Durable host-owned sampling and addressed form/URL elicitation execute on bounded
  host workers independently of transport reception. Interactive and headless hosts
  share authorized inspection/reply commands; saved responses replay without model
  recall, and blocked callbacks cannot monopolize I/O or erase late evidence.
- Host callback outcomes distinguish underlying work completion from RPC reply
  delivery. Acknowledged timeout errors retain uncertain reservations; explicit
  reconciliation preserves the original reply. Usage receipts retain unknown
  values separately from measured zero.
- Native MCP result/error evidence preserves original payload bytes before JSON
  normalization, including escaped member names. Pending and unconsumed replies
  reserve bounded response capacity before request transmission.
- Correlated MCP JSON-RPC errors retain protected code/message/data in durable
  attempt evidence, including URL-elicitation-required errors. Graph-visible
  failures remain redacted, and inspecting errors cannot dispatch or retry work.
- Independent MCP client-service validation for multimodal sampling, balanced
  tool-use histories and tool choice, form/URL elicitation, and roots. Form numbers
  include fractional values as required by the authoritative MCP TypeScript model.
- Native MCP clients can link durable owner leases and store-scoped session epochs;
  request/event delivery rechecks ownership and expired leases stop reception.
  Run sessions verify actual persisted principals and fences without borrowing
  independent host-work budgets.
- Transactional host MCP ownership, persistent session epochs, callback work intent,
  saved replies and receipts, delivery facts, cumulative usage, and bounded late
  evidence storage. Private SQLite schema 10 deliberately rejects earlier stores.
- Protected MCP evidence inspection now includes prompt, resource, and template
  attempts, with explicit operation kind, bounded original bytes, and delivery
  evidence; tool-only normalization and inference remain independently restricted.
- Run-owned native MCP operations use the same persistent dispatcher as host-owned
  sessions, without exclusive reader leases. Per-attempt ingress limits, exact
  deduplication keys, cooperative stop hints, and sticky ambiguous-session failures
  remain independently enforced.
- Persistent native MCP client sessions with bounded idle event delivery, reverse
  ping, concurrent request correlation, cooperative cancellation, stdio/Streamable
  HTTP transports, SSE resumption, explicit session epochs, and observable overflow.
- Validated MCP client service configuration, finite session limits, distinct
  host/run owner identities, callback context, and protected structured RPC errors.
  These types form the bidirectional client foundation; native transport integration
  and durable callback execution are tracked in the MCP conformance inventory.

## [0.1.0] - 2026-11-02

### Added

- HTLK IR Draft 0.1 compilation from standalone source, exact source bundles, and
  canonical documents; module interface inspection and public-port graph joins.
- Shared canonical executable records, deterministic CBOR/JCS, content identities,
  bounded codecs, and semantic analysis of types, graphs, expressions, and schemas.
- Native Rust evaluation and explicitly linked pure libraries, including metered
  `htlk.mcp-content` text, JSON, candidate-selection, and checked-narrowing helpers.
- Durable SQLite/Actix execution with fenced ownership, immutable artifacts,
  authenticated idempotent admission, typed waits, exact-action approvals,
  cancellation, additive extension, checked recovery, and protected inspection.
- Source metadata outside executable identity, completion audit promises,
  immutable retention tombstones, and reference-safe garbage collection.
- MCP 2025-11-25 stdio and Streamable HTTP JSON/SSE, pinned descriptors, run-owned
  sessions, delivery-aware retry/deduplication, cancellation, and bounded cleanup.
- Uniform tool-result envelopes for schema-less, text, structured, and multimodal
  results; bounded literal JSON extraction, protected evidence, passive inference,
  immutable schema revisions, and explicit adoption.
- Explicit engine run selection with `ExecutionScope::Attached`, bounded idempotent
  attachment, and a separate intentional store-wide mode.
- Six interactive lessons, reusable workflow/live-session examples, independent
  transport peers, process-kill recovery and concurrency tests, and per-crate
  line/branch coverage gates.
- Coordinated workspace packaging/publication and warning-free API documentation
  artifacts in CI and releases.

### Changed

- Separate bounded executable representation, semantic analysis, and runtime
  admission. Model construction alone does not establish semantic validity.
- Keep compiler results immutable while attached to analysis; detach owned data
  with `CompilationSuccess::into_artifact`.
- Use context-free model expression/node/scope/edge conversion APIs. Contextual
  legality belongs to analyzer checks at actual use sites.
- Use `BuiltinType`, `ValueTypeKind::Builtin`, and `ValueType::builtin`; canonical
  result names are `McpToolResult`, `McpResourceResult`, and `McpPromptResult`.
- Align HTLK-owned formats on `0.1`, contracts on `preconditions`/`postconditions`,
  and envelopes on `htlk.executable.graph`. Earlier draft source needs explicit
  updating and recompilation; bytes and history cannot be relabeled.
- Replace direct tool application outputs with `McpToolResult`. Output schemas are
  optional; trusted compiler policy/document inputs and independent runtime result
  policy selection pin interpretation. Old binding records have no legacy decoder.
- Require private SQLite schema version 7; incompatible databases are rejected
  without automatic migration or deletion. Rebuild disposable development state explicitly.
- Consolidate human guides and technical authorities; separate agent instructions
  and remove completed plans, reports, and workstation-specific acceptance tooling.

### Fixed

- Pin the third-party notice generator consistently across CI, release validation,
  and contributor instructions so an upstream tool release cannot silently change
  the expected license text.
- Capture crash-recovery test baselines after the worker exits so its final commits
  cannot be mistaken for changes made by an unattached recovery engine. Exercise
  skipped-child recovery explicitly, including its absent admission checkpoint and
  unchanged immutable record.
- Recheck progress after external-work scans to avoid false invariant failures
  when host replies commit concurrently; retain stable impossible-state detection.
- Make approval denial and deadline acceptance transactional; preserve classified
  replies, causal diagnostics, terminal winners, and fallback liveness.
- Preserve MCP sessions across nodes in a run; fail expired/ambiguous sessions
  without replacement or unauthorized replay. Resume saved responses locally even
  when extension changes accounting ancestry.
- Correct catalog/schema-context validation, nested union projection, prompt
  parameter checks, conditional-writer analysis, and bounded diagnostic accounting.
- Support explicit float prompt parameters with deterministic shortest-round-trip
  rendering while preserving argument type identity.
- Update pinned Tokio and TLS dependencies for the applicable RustSec advisories.

### Removed

- Placeholder IR, standalone CBOR/digest crates, embedded Lua, unused templating,
  provider, SDK, and vector dependencies. Shared model/analyzer/runtime layers
  provide the active implementation.
