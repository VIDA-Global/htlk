# Runtime internals

This maintainer reference describes private representations and transactional
invariants. The [runtime specification](../specs/runtime-spec.md) owns portable
semantics; the [runtime guide](runtime-guide.md) covers host integration. Private
records are not an additional supported wire format.

## Storage compatibility

The storage roles have distinct application and schema identities:

| Role | SQLite application ID / version | PostgreSQL application / version |
| --- | --- | --- |
| Runtime execution | `0x48544c52` / 20 | — |
| Management | `0x48544c44` / 1 | `htlk.data.postgres` / 1 |
| Combined compatibility | `0x48544c4b` / 20 | `htlk.runtime.postgres` / 7 |

`execution_binding` pairs the owner in `runtime_identity` with the namespace
in management's `data_identity`. The execution `graphs` table retains exact
verified pins; only management has `graph_provenance` in a split deployment.
`start_assignments` indexes the canonical request scope by digest and compares
its exact bytes on lookup. Assignment commits before local acceptance. The two
transactions can leave a pin or assignment without a receipt. Neither indicates
success. Only a local receipt can resolve an uncertain start.

`report_offsets` records the last consumed inspection change per owner.
The publisher reads bounded pages and uses each header's committed position.
It rechecks the cursor and updates `run_summaries` and that cursor in one
management transaction. Older observations cannot replace a higher sequence.

`ExecutionStore::open` requires an existing bound SQLite file. Provisioning
initializes an empty database in one immediate transaction. Earlier and later schema
versions, foreign application IDs, and nonempty unrecognized databases fail without
relabeling or deletion. There is no automatic migration or legacy binding decoder.
Matching `0.1` format labels do not permit changed interpretation of saved effects.
File stores require WAL, synchronous FULL, foreign keys, and bounded busy timeout.

A private dedicated thread owns each SQLite connection. Cloned store handles share
its FIFO operation queue. Dropping a caller future does not cancel queued storage
work; explicit close drains earlier operations and closes all clones. Independent
connections continue to arbitrate authority through immediate SQLite transactions.
Each SQLite connection reuses up to 128 prepared statements. Bindings are
cleared on return; the cache stores neither query results nor policy decisions.

For an intentionally disposable development store: stop its owners, reconcile any
test-owned external resources from retained evidence, identify the exact database
and its `-wal`/`-shm` companions, and remove that identified state explicitly. Build,
compile, and register fresh executables under current selections. Removing local
history neither reverses external effects nor cleans remote resources. Fixture
maintenance is described in [testing](testing.md#native-identity-and-fixtures).

`SqliteStore` is trusted infrastructure. Its caller establishes admission,
authentication, value checks, and application authorization. `StoreConfig` bounds
codec metadata, page sizes, and busy timeout. Structured errors omit database paths,
submitted values, and raw SQLite diagnostics.

### Storage operation boundaries

The relational implementation has three distinct responsibilities. Keep the
following distinction when choosing what can be shared between runtimes:

| Responsibility | Tables and operations | Consistency |
| --- | --- | --- |
| Registration | `graphs`, `graph_provenance`; register, inspect, attach source and producer evidence | Exact immutable envelope and detached evidence commit together |
| Execution | `runtime_identity`, `runs`, `host_receipts`, `record_heads`, `checkpoint_payloads`, `commands`, `journal`, `outbox`, artifacts and late results | One fenced local transaction per accepted boundary, including referenced executable and value identities |
| Observation | `inspection_*`; historical reads, change feed, versioned record navigation | Authoritative positions commit with execution. A reporting consumer can lag; its cursor is independent of host outbox acknowledgment |

Execution dependencies are transitive. For example, an artifact alias needs
retention protection from its producer. MCP callbacks can charge an ancestor
and update a run in the same transaction; `mcp_*` tables for the owner,
epochs, interaction, URL, subscription and task ledgers participate in that
domain. Moving only one of those records to another database would lose the
original rollback guarantee. A reporting row cannot authorize a retry, a
lease, an artifact read or a callback.

Backend implementations preserve the following compound operations. Preparation
and representation checking do not replace rechecking authoritative state inside
the committing transaction. The runtime specification owns
[backend equivalence](../specs/runtime-spec.md#141-storage-backend-equivalence).

| Domain | Facts that share an atomic boundary | Independent observable invariant |
| --- | --- | --- |
| Registration | Immutable envelope and detached provenance | Failure publishing provenance leaves no partial registration |
| Run initialization | Run header, initial records/artifacts, creation/initialization journal, outbox, host receipt | Duplicate principal/method/target/key creates one run; changed arguments conflict |
| Authority | Owner, fence, expiry, committed time, ownership journal/outbox | Independent coordinators cannot simultaneously acquire a live run |
| Transitions | Revisions/finality, root/outcome, command receipt, journal/outbox | One CAS winner; rollback publishes no partial output |
| Terminal receipts | Final reply, terminal-only journal entry, outbox | A receipt cannot revive a terminal run |
| Artifacts | Accepted metadata, complete output manifest, producer uniqueness | Staging is not publication; one producer slot has one immutable identity |
| Retention | Reference checks, expiry tombstone, journal/outbox, collection decisions | New aliases cannot race expiry into accepted dangling references |
| MCP work | Owner/epoch/interaction authority, counters, claim/reply, receipts/events | Quotas cannot overspend; an existing intent cannot authorize redispatch |
| Run callbacks | MCP facts plus ancestor reservations and ordinary run transitions | A failed compound commit changes neither accounting domain |
| URL interactions | Protected parameters/error links, consent receipt, reply protection | Consent and server completion remain separate immutable facts |
| Subscriptions | Desired consumers, operation claim/outcome, revision and gap | Concurrent consumers produce one authoritative subscription operation |
| Received tasks | Task state/result, underlying interaction facts, cancel receipt | Cancellation does not release uncertain underlying work |
| Remote tasks | Intent, acceptance, snapshots, final/create/retrieval evidence | Retrieval failure cannot invent an execution outcome |

Record, journal and evidence pages are bounded by rows and aggregate retained
bytes. Multi-query reads requiring a coherent view use a database snapshot. Lazy
expression/source decisions must not become eager database reads when adapting a
backend. Recovery rebuilds derived indexes from authoritative metadata, and replay
does not acquire provider capabilities.

### Historical inspection projections

`append_event` queues bounded record identities for `inspection_headers`,
stable run/record ordinal catalogs and `inspection_changes`. A record change
also carries its pinned version; the feed projects only its metadata.
The worker publishes those projections inside the authoritative transaction, once
per physical commit. These read indexes are not a replacement recovery journal.
They never contain artifact value blobs or become retention roots. Artifact producer
index rebuilding does not rewrite historical projections or accepted outcomes.

Bounded pure decision batches can include pending guards, admissions, skips,
eval completions and dependent decisions. Only calculation code can see
proposed records and outputs; selected values still require current authorization
and byte verification. A draft can open a scope or settle a previously
opened child. External operations, waits and root completion require a
separate publication. Step, time and byte limits bound the draft. A metered
batch checks the processing grant before it can publish.
Batches apply each logical decision against earlier writes in the same
transaction, publish the run header once, and insert the per-command receipts and
per-sequence outbox hints as bounded groups. Pure command receipts reconstruct the
original digest from the indexed authoritative journal entry; other transitions
still use the command receipt table. The journal retains logical decisions;
inspection ordinals are allocated only for new run and record keys.

Fresh split SQLite files use layout 22. For each committed transition, the
execution worker stages its original journal row in the accepting transaction.
Each checkpoint points to its own value in that row, using a stable integer
entry key, the run's sequence and a checked byte range. The original command
receipt, delivery sequence and audit event survive unchanged. Reads require
the same run, sequence and event type. The SQLite function `htlk_checkpoint`
checks the range and payload digest before returning the canonical bytes.
This function is registered by the runtime on layout 22 connections. Use
runtime inspection to resolve payloads. Initialization, terminal receipts
and expiry use separate payloads. Failed validation rolls back the event,
head, history and notices together. The journal must outlive all references
to it. Foreign keys prevent deleting referenced entries.

Existing split files reopen as layout 20 or 21 without conversion. Only
layout 22 uses journal ranges. Layouts 21 and 22 share checkpoint keys. The first checkpoint insert assigns
an integer primary key. Revisions preserve it, so inspection and current
checkpoints share a single identity index. Historical reads get creation
positions and payloads from the committed version history. A rolled-back
insert exposes no ordinal. Existing layout 20 split files continue using
their separate key table without conversion. Earlier runtimes cannot open
layout 21. Combined SQLite files and PostgreSQL retain their layouts.

`inspection_clock` allocates a transactional position just before publication.
Repeated changes to one record in a transaction project only its final version;
the final per-run journal sequence bounds all its feed entries. PostgreSQL accumulates
identities across released savepoints and discards rolled-back identities.
Current and historical records reference the same immutable canonical checkpoint
bytes. Content keys are checked against exact bytes on reuse. Checkpoint bytes are
separate from artifact values and follow journal history retention.
Creation plus initialization therefore exposes one committed initialized boundary,
not an addressable prefix at sequence one. Failed transactions publish no position,
version or change. The store namespace survives reopen; explicit disposable-state
reset creates a new namespace. Incompatible old stores are not backfilled or migrated.

`inspection_commits` records per-position run, record and change ordinal high-water
marks. Historical discovery bounds candidate keys before indexed version lookup,
avoiding replay from sequence one, complete-run aggregation and scans into later
commits. Run filters examine at most the requested candidates; an empty matching
page can still advance. Feed offsets are exclusive, may have gaps, and are independent
of the acknowledged outbox. Ordinary reads do not mutate consumer state.

Coverage is limited to historical headers, authoritative runtime records, accepted
artifact metadata/tombstones and journal bounds, including recorded MCP observations.
Mutable MCP adjunct and transport-evidence tables are excluded; detached source reports
are immutable by digest but their attachment inventory is not pinned. No query joins
latest adjunct metadata into a historical result. Cross-run artifact origins use the
immutable accepted artifact identity index and the same historical creation bound.
Current artifact expiry and selected byte-size checks share the byte-read transaction.

`Inspector` adds current application discovery/structure/content checks over these
trusted store methods. It owns no engine or registry. Structural results allowlist
metadata; full payloads, raw journal writes and values require selected content access.
Reference and query-cursor tokens bind namespace/pin/selectors without granting access.
Original executable witnesses support historical navigation without native admission.
The [inspection contract](../specs/runtime-spec.md#151-read-only-historical-inspection)
owns portable semantics; [the guide](runtime-guide.md#pinned-history-without-an-engine)
covers caller procedures.

### PostgreSQL layout and execution

The optional `postgres` feature provides native PostgreSQL tables in a dedicated
host-selected schema. `PostgresStore::initialize` transactionally creates an empty
recognized layout; `PostgresStore::open` requires existing state. The metadata
application is `htlk.runtime.postgres`, layout version **7**. Initialization and
opening also compare the exact embedded layout digest; a matching version label
cannot reinterpret a different private layout. Initialization and
multi-domain operations use an exclusive database/schema-scoped transaction
advisory lock. Ordinary commits, acquisition, renewal, and parking take the shared
form of that gate and then take a per-run advisory lock. Receipt-only retries
do not lock a database row or generate WAL. Exclusive operations
coordinate retention, callback accounting, initialization, and ID-block reservation
against those run writers. Time probes are read-only and account for committed run
timestamps. Journaled writers lock the inspection clock
at publication and hold it through physical commit, preserving committed positions
and ordinals. PostgreSQL resolves record keys and inserts final record versions
in ordered batches of up to 64 distinct keys. The position's watermark is written
after all versions, in the same transaction. Domain write boundaries use
savepoints inside READ COMMITTED transactions. Selected scheduling, journal,
and historical reads use REPEATABLE READ READ ONLY transactions without an
advisory lock. A single-statement read of a record, header, clock, inspection
position or artifact metadata uses PostgreSQL's implicit transaction under
those same session defaults. Writers explicitly request READ WRITE. Multiple
statements still use one explicit snapshot. The retained-value query projects
content only after checking expiry and both byte limits. Positive tombstone
probes still go through full validation in that snapshot.

`PostgresOptions::statement_cache_capacity` defaults to 256 prepared statements;
zero disables caching. Single-row lookups use their native prepared query directly.
Scans use server cursors with `PostgresOptions::fetch_rows` rows per fetch
(16 by default) and incremental domain decoding and page accounting.
Indexed point predicates retain exact-byte comparisons alongside generated lookup
keys. Identity triggers recheck insertions and identity-column changes; ordinary
revision/lease updates do not repeat unchanged preimage registration.

Cloned handles share a dedicated worker and a queue bounded by
`StoreOptions::queue_capacity` (4096 waiting calls by default).
Independent opens create independent connections. Timeouts bound connection,
authority lock, statements, and admitted operations. A dropped waiter does not
cancel admitted work. Close drains earlier work and closes every clone of that
handle. There is no automatic replay of database operations. A lost commit reply or
uncertain synchronous replication confirmation returns `StoreError::CommitUnknown`
and quarantines the connection; reopen and reconcile the original durable receipt
before further effectful progress.

The worker drives its own Tokio PostgreSQL protocol runtime. It co-polls each request
and `Connection::poll_message` in one ordered driver. An empty simple-query boundary
drains earlier responses before the dedicated COMMIT observation window. A fixed-size
latch records any notice with structured nonlocalized `WARNING` severity during that
window; a missing severity classification also fails closed. It never stores or logs
raw notice messages, details, SQL or execution content. Ordinary notifications and
benign notices do not change success classification. Completion requires the request's
`ReadyForQuery`, including warnings after `CommandComplete`; an asynchronous message
following completion cannot contaminate that request or a later commit. Both worker
transactions and initialization/opening use this guarded commit path.

The connection deadline covers TCP, TLS negotiation and authentication; protocol I/O
also observes the operation deadline. Bounded asynchronous-message processing yields
to those deadlines. Timeout or uncertainty drops the protocol connection/socket,
including buffered responses, so it cannot be reused. Only explicit
integrity/serialization/deadlock rollback or a pre-send refusal establishes a known
failed commit; other ambiguous COMMIT failures retain uncertainty. No rollback is
attempted as a remedy for an uncertain commit.

An existing command receipt can be returned by a read-only transaction that emits no
new WAL and performs no replication wait. Local receipt reconciliation therefore
preserves acceptance/identity evidence without establishing replicated durability.
The public API has no per-commit replication attestation; warning capture does not
enforce a host's selected HA policy against administrative policy changes. Deployments
requiring synchronous redundancy keep protected writes stopped until that redundancy
is restored. The [host guide](runtime-guide.md#choose-and-provision-storage) describes
the boundary; failover and stale-worker qualification are separate from this fix.

Canonical CBOR and protected values remain BYTEA. Arbitrary indexed string
identities also retain exact UTF-8 BYTEA, including NUL. Generated SHA-256 lookup
keys bound PostgreSQL B-tree entries; checked preimages prevent a collision from
becoming identity equality. Pages compare original identity bytes, not lookup
digests or locale collation. Private flags use checked BIGINT 0/1 values, while
counters, revisions, fences, and milliseconds retain signed i64 bounds. Staged
artifact bytes do not publish accepted metadata. The native layout has its own
constraints and deferred producer links; it does not embed a SQLite database.
The driver bounds selected text/byte fields before retaining owned row buffers:
SQLite checks borrowed field lengths before copying, and PostgreSQL guards
projected fields on the server before transmitting them. Oversized fields fail
instead of becoming NULL or optional absence. Metadata compatibility reads are
bounded independently of the stored metadata's claimed version or digest.

### Host MCP interaction storage

The store includes owner-scoped MCP leases, epochs, interactions, receipts, journal
facts, and a bounded late-reply inbox. Host sessions use their own namespace rather
than synthetic graph runs. Immediate transactions arbitrate duplicate work claims
across connections. Only a newly committed `McpWorkClaim::Started` permits dispatch;
an existing intent remains uncertain, and a saved reply is reusable without recall.
Lease takeover does not reset spent calls or outstanding reservations. Reply bytes
and protection are recorded before delivery facts, and transport acceptance is
distinct from application consumption.

Underlying `McpWorkDelivery` is independent of sending a callback reply. An RPC error
can be recorded and acknowledged while model work remains uncertain. Per-interaction
charged/outstanding flags independently reconcile the owner counters before admission.
Usage receipts distinguish unknown tokens/cost from observed zero.

Late replies cannot publish outputs or release reservations. Explicit settlement
against an exact retained known-completion or not-started receipt can release
uncertain concurrency while preserving cancellation, original RPC replies, and spent
calls. Uncertain late evidence cannot settle work. These store APIs are trusted infrastructure;
native callback admission and authenticated frontend APIs require their separate
runtime integration described in the [client contract](../specs/mcp-client-spec.md).

URL lifecycle storage uses owner/server/session/elicitation-ID digests. Protected
parameter/error blobs retain complete metadata; journal and host events carry only
opaque local identities. Callback consent derives from the existing immutable
callback reply rather than a dual-written URL response. Error-originated decisions
have their own principal/key-bound receipts. Consent and first server completion
are independent facts; completion does not release work reservations, replace an
RPC outcome, or authorize an operation retry. Complete required-error lists commit
atomically, and run-origin admission independently rechecks the actual outstanding
attempt, ancestor protection and deadline through the existing run admission seam.
Notifications require the live epoch; historical inspection and exact receipt
lookup survive closure under current authorization and ownership.

## Ownership and atomic transitions

`create_run` publishes header, `run_created`, and outbox hint atomically. `acquire`
requires unowned/expired authority and increments a fence; a live owner cannot be
replaced even under the same owner name. `renew` preserves the fence, cannot shorten
expiry, and rejects expired authority. Time uses the maximum of trusted observations
and committed time. Leases expire at their deadline. Immediate transactions, rather
than actor serialization alone, arbitrate separate connections.

`commit(lease, transition)` checks current owner/fence/expiry, run status, command
identity, expected fingerprint, record revisions/finality, and terminal transition
inside one transaction. Keys are `(run, RecordFamily, opaque ID)`. Insertions create
revision one; updates require the exact previous revision; final records never change.
Records, root changes, outcome, journal, outbox, and command receipt commit together.
Each consumer validates its own typed payload before this boundary.

Reply/approval acceptance and successful invocation/scope boundaries recheck persisted
deadlines at commit time. Denial commits failure with its disposition. Deadline
conflicts roll back acceptance before applying the due recursive stop.
Response persistence deliberately does not compare usage/reservation revisions:
extension can change ancestry. Capacity release retries locally from the recorded
response and never resends the operation.

Internal receipts hash `['htlk.store_command', '0.1', actor, causation, run_id, body]`.
The lookup key, timestamp and owner/fence are excluded so a new owner can retry the
same command. Authority is still checked before receipt lookup. Host receipts use
the separate `htlk.host_request` domain and authenticated principal/method/target.

## Journal and outbox

Rows retain run, contiguous sequence, closed event kind, `record_version='0.1'`,
actor, nondecreasing time, causation, optional command key, and canonical payload.

```text
run_created:         [fingerprint, root_scope_id]
ownership_acquired:  [owner, fence, expires_at_ms]
ownership_renewed:   [owner, fence, expires_at_ms]
ownership_parked:    [owner, fence, eligible_at_ms]
records_committed:   [owner, fence, body]
run_initialized:     [body, [principal, method, fingerprint, key, digest, expiry]]
terminal_receipt:    body
artifact_expired:    body

body = [writes, terminal_status_or_null, new_root_or_null, expected_fingerprint_or_null]
new_root = [fingerprint, scope_instance_id]
write = [family, record_id, expected_revision_or_null, final_boolean, canonical_payload]
```

Writes sort by `RecordFamily` enum order then decoded UTF-8 ID; duplicates fail.
Terminal cancellation no-op receipts can insert only one final reply, without
changing lifecycle, root, or ownership. Expiry can insert only the final tombstone.
Replay enforces these restrictions and checks time, authority, finality, command
uniqueness, and root changes. Discard partial reconstruction after any error.
Pages and aggregate retained reconstruction bytes are bounded.

Each journal insertion adds an outbox notice in the same transaction. A pure
batch stores one range with an acknowledgment bit per journal sequence. Hints
redeliver until idempotent acknowledgement. They do not authorize acceptance or make
external effects transactional. Execution recovers from authoritative records,
not from assuming a notification was delivered exactly once.

## Identity and frozen checkpoints

Runtime domains hash deterministic CBOR arrays `['htlk.' + domain, '0.1', ...args]`.
Compiler record domains instead hash a text prefix plus canonical record bytes.
Run IDs remain opaque strings; counters fit signed i64. Attempts/extensions are
one-based, iterations/approval generations zero-based. Full preimage byte/depth
accounting precedes hashing; value trees are borrowed rather than cloned.

`ValueDigest` binds declared source type and value. `ArtifactId` additionally binds
producer/port provenance. Storage addresses hash exact canonical value bytes.
Identical bytes can be shared under different types and producers. Staging publishes
no accepted metadata. Final artifact metadata, complete successful output manifests,
and producer-slot uniqueness commit together. Failed nodes cannot publish ordinary
outputs; accepted metadata and parent lineage remain immutable. Recovery rebuilds
producer indexes from checked metadata, not the reverse.

`InputManifest::freeze` requires exactly one entry for every declared input,
including explicit optional absence. Required absence is a skip decision, not an
admitted manifest. Logical entries are `{state:'absent'}` or
`{state:'value', artifact_id:...}`. Trusted labels are sorted unique decoded UTF-8
strings without Unicode normalization. The input hash preimage is:

```text
['htlk.input', '0.1', [
  {name, port:{type:normalized_type, required:boolean}, state:'absent'}
  OR
  {name, port:{type:normalized_type, required:boolean}, state:'value',
   content_digest:typed_source_content_digest, label_digest:security_label_digest}, ...
], frozen_influence_label_digest]
```

Entries sort by decoded UTF-8 port name. Labels hash
`['htlk.security_labels','0.1',sorted_unique_label_array]`. Artifact IDs are retained
but excluded from content-equivalence hashing; declarations, requiredness, absence,
content, and labels affect it. A matching hash grants no access. Encoding uses a
closed versioned checkpoint with entries, influence labels, and input hash. Decoding
rechecks canonicality, authoritative port declarations, full inventory, and hash;
it cannot repair missing protection or replace declarations silently.

## Binding and influence

`reduce_binding` is a pure proposal. It bounds/sorts candidates, evaluates every
guard in canonical order, and waits for all guards before resolving errors,
conflict, absence, or one source. It never resolves false/conflicting/pending groups.
Source resolvers read local state, not external services. All evaluated guard
influences contribute, including false guards; source labels contribute only after
unique selection. Secondary causal failures are retained in deterministic order.

`reduce_admission` evaluates a node guard before inspecting inputs, then settles
every binding and selects errors before required absence, ordered by UTF-8 port
name. The coordinator integrates these proposals with actual-value checks,
authorization, contracts, frozen manifests, and durable commits.

`InfluenceContext` retains enclosing base/control protection and authorizes only
actual value/outcome reads. Unevaluated lazy branches neither load artifacts nor
inherit unread data. Repeated reads are traced once per evaluation; a new evaluation
rechecks policy. Projection cannot strip root labels. Missing metadata fails closed;
denial and metadata exhaustion are errors, never false, null, or successful absence.
Failures and absent results retain influence as well as values.

## Recovery and concurrent progress

Each active coordinator keeps a bounded scheduling working set. One worker pass
advances one decision before returning to the mailbox. Matching journal sequence
permits reuse of scope, invocation and already recorded guard metadata; successful
successor commits update the local records, and sequence gaps drop the working set.
An observed pending unconditional dependency can defer that admission until the
producer changes. Conditional guards and selected artifact values still use the
ordinary reducer and current access policy. The store rechecks the observed
sequence for commits based on that working set, alongside normal fence and CAS checks.

An observed quiescent run with no MCP attempt state can release its slot. The
parking transaction compares the observed sequence and fence, persists the next
eligible time, clears the owner, and journals the authority handoff. A committed
reply before this transaction makes the parking proposal stale. A reply after
parking claims a new fence, validates the checkpoint and commits the command,
then makes the run eligible for normal scheduling. Failed handoffs recover by
lease expiry. Provider attempts retain their existing owner and recovery rules.
With processing metering, a coordinator that must retain a provider fence
holds a quiescent wait locally until its wake time or a host command. It
continues lease and deadline checks without polling the graph for grants.
Both forms of parked wake require metered validation for ordinary commands.
Cancellation alone verifies the same durable evidence under the current fence,
checking producer slots without rebuilding them, then commits the stop and
receipt together.
The supervisor reconciles eligible IDs in bounded pages, with local wake hints
following admission, host commands and slot release.

Recovery re-admits all exact origins and checks definition/use IDs, complete frozen
manifests, artifacts, waits, attempts, normalization observations, and adopted
reservations. Saved responses resume local validation; uncertain unsafe sends fail
without blind replay. Pure missing decisions can recompute under exact code and
frozen inputs. Journal reconstruction alone never executes providers.

Before declaring a stable no-progress state `E_INVARIANT`, the reducer must recheck
the journal sequence **after all external-work scans**. A concurrent accepted host
reply may have removed an observed wait while also enabling work. A changed sequence
requires a fresh reduction. Stable impossible states still fail; genuine future
timers/open requests remain blocked. Deterministic interleaving and deadline
controls live in `crates/htlk-runtime/src/execution/step/tests.rs`.

Deadline/cancellation stops fence acceptance before signalling attempts. Calculation
and deadline control share recursive stop semantics. Stale results trigger a fresh
pass under the live owner, preserving fallback liveness. Fences prevent local stale
acceptance, not already-sent remote effects.

`RuntimeFailure` commits a fixed redacted graph-visible code/message. Protected
causal IDs, canonical sites, and secondary validation evidence are separate.
Inspection redaction cannot change errors seen by graph expressions. Invocation
terminal states cannot transition even to themselves; duplicate commands return
receipts. `blocked` is a rebuildable scheduler observation, not a lifecycle state.
