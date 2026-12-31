# Testing and fixture maintenance

Use [CONTRIBUTING.md](../CONTRIBUTING.md#development) for the complete required
repository checks. This guide explains what those checks establish, the behavioral
coverage map, instrumented measurements, and intentional fixture updates.

## Test reliability

Name a test for the behavior it proves. Separate setup, action and assertions,
and check an observable result rather than duplicating implementation logic.
Use isolated stores and controlled local peers. Prefer bounded waits on events
to arbitrary sleeps; clean up processes, threads and temporary data on failure.
For generated inputs record the seed and retain a minimized regression case.
Preserve first-attempt failures when retrying. Review recurring failures and
duration changes against the same backend and environment before diagnosing
flakiness. Do not silence failures with `#[ignore]`.

Run `bash tools/quality.sh policy "$base"` from the
[quality environment](quality-gates.md#reproduce-a-candidate) to exercise the
quality checks themselves. Negative cases cover rejected dependencies, transferred
lint suppressions, malformed files, workflow failures and weakened limits.

## Goals and measurement

CI and release validation enforce per-crate coverage thresholds from
[`coverage-thresholds.json`](../tools/coverage-thresholds.json) and the branch baseline
file below. See [quality gates](quality-gates.md) for patch coverage. Adequacy is judged
alongside independent observable invariants, fault scenarios, and remaining reachable
paths. Branch and region reports help identify untested decisions and error paths;
line counts are supporting diagnostics, not substitutes for behavioral coverage.
Improve coverage as high as reasonably practical, prioritizing meaningful independent
invariants over tests that merely repeat implementation details. Per-crate reporting
keeps a large crate from concealing another's gaps.

The primary measurement uses Rust **1.98.0** and `cargo-llvm-cov` **0.9.1**.
The separate branch measurement uses **nightly-2026-10-20**, since Rust branch
instrumentation is experimental. Its baselines live in
[`coverage-branch-thresholds.json`](../tools/coverage-branch-thresholds.json).
CI sets `CARGO_PROFILE_DEV_DEBUG` and `CARGO_PROFILE_TEST_DEBUG` to
`line-tables-only` so complete test and package builds fit hosted runner disks
while retaining source-line diagnostics and full coverage instrumentation.
Toolchain upgrades require reviewing both reports: different LLVM/Rust versions
can assign different line/region counts to the same source.

Reports cover `crates/*/src/` and the facade's `src/`. The facade currently only
reexports APIs and has no executable lines; it is reported as **n/a**, with a
100% baseline for any future executable code. Integration tests, peers, examples,
dependencies and generated build output are outside the reported source paths.
Existing crate-local unit tests share their production source files and appear
in LLVM's file totals. All tests still execute. No production coverage-skipping
attributes or coverage-specific behavior are used.

Download the `coverage-line-<SHA>` and `coverage-branch-<SHA>` CI artifacts for
current exact counts, machine-readable JSON, LCOV and annotated HTML. Open
`html/index.html` for the source view. Per-crate percentages and uncovered-line
counts are also written to the GitHub Actions job summary.

## Running locally

Install Node.js 24 for the independent local MCP peers. These tests use loopback
ports, local child processes and isolated temporary SQLite databases; they require
no service credentials or remote MCP server.

The default-feature Rust suite uses SQLite. The `postgres` feature additionally
requires PostgreSQL 16 or newer and an explicit `HTLK_TEST_POSTGRES_URL`. A missing
test database is an error when those tests are enabled. For a disposable local
PostgreSQL 18 service, run this in a separate terminal:

```console
docker run --rm --name htlk-postgres --env POSTGRES_PASSWORD=htlk-test --env POSTGRES_DB=htlk_test --publish 127.0.0.1:55432:5432 postgres:18
```

Then configure the local test connection before running all-feature commands:

```console
export HTLK_TEST_POSTGRES_URL='host=127.0.0.1 port=55432 user=postgres password=htlk-test dbname=htlk_test sslmode=disable'
```

Tests allocate uniquely named schemas within that disposable database. They do not
use application deployment credentials or external MCP services. Select another
unused host port if necessary.
Docker is also required for the isolated server-crash campaign. That test creates
its own disposable container, kills the database process after acknowledged commits,
restarts the same volume, and checks receipts, records, journal and higher-fence
takeover. It does not restart the configured shared test service. Set
`HTLK_TEST_POSTGRES_VERSION=16` to use PostgreSQL 16 for this isolated campaign;
the default is 18.

Shared runtime campaigns select their test-only factory with
`HTLK_TEST_BACKEND=postgres`; the default is SQLite. Production store constructors
never inspect these variables. File-store scenarios derive the PostgreSQL schema
from the exact test path, so independent connections and killed/restarted subprocesses
reopen the same state. Real wall-clock campaigns use longer finite I/O/lease budgets
for PostgreSQL; fake-clock deadline tests retain their exact logical timestamps.

To execute shared workflows, native MCP peers, crash/restart and stress scenarios
on PostgreSQL after configuring the service:

```console
HTLK_TEST_BACKEND=postgres cargo test --workspace --all-features --locked
```

CI and releases run that complete campaign on PostgreSQL 16 and 18 through
`.github/workflows/postgres.yml`. Default-feature and backend-only compilation are
checked independently. CI and releases also execute the SQLite-only workspace
library and example tests and the PostgreSQL-only runtime library and host example
tests. SQLite-native format/fault tests require its feature; shared behavioral
tests select the enabled backend when only one is compiled.

`tests/runtime_split.rs` checks separate SQLite execution with SQLite management
and, with both features, PostgreSQL management. It races independent owners,
interrupts admission after assignment and verifies retries, cold recovery,
detached evidence and reporting. `tests/runtime_crash.rs` also kills split
workers after response, intent, wait and loop checkpoints and reopens only
the execution file. The combined-store cases still follow `HTLK_TEST_BACKEND`.

`crates/htlk-runtime/tests/postgres_store.rs` additionally uses an independent
plaintext loopback protocol proxy that observes PostgreSQL's successful COMMIT
response and drops it before delivery. Reopening must recover the original command
receipt, and a committed MCP intent must return existing work rather than another
dispatch claim. Separate tests cover stalled TLS/authentication, lock/statement/
operation deadlines, deferred-constraint rollback, oversized stored fields, and
conflicting lookup preimages. Worker tests fill the entire bounded queue and prove
that abandoned admitted calls run while cancelled capacity waiters do not.

### PostgreSQL synchronous acknowledgment qualification

`crates/htlk-runtime/tests/postgres_sync_rep.rs` creates its own uniquely named
disposable Docker container with an actual primary and physical standby PostgreSQL
process. It never reads `HTLK_TEST_POSTGRES_URL` or changes a shared/application
database's replication settings. Both ports bind only to host loopback; cleanup
removes its container and volumes. Select PostgreSQL 16 or 18 explicitly:

```console
HTLK_TEST_POSTGRES_VERSION=16 cargo test -p htlk-runtime --no-default-features --features postgres --test postgres_sync_rep --locked
HTLK_TEST_POSTGRES_VERSION=18 cargo test -p htlk-runtime --no-default-features --features postgres --test postgres_sync_rep --locked
```

The campaign first confirms healthy named synchronous replication and independent
standby replay through a primary WAL checkpoint after the receipt. It then stops the
standby while retaining the required synchronous configuration. An independent
connection must observe the exact tagged backend executing `COMMIT` in `SyncRep`
before server cancellation. Client timeout, server cancellation, and cancelled schema
initialization must retain uncertainty. Failed connections reject later operations;
an independent activity query also confirms the cancelled connection's socket closes.
Reopening uses public Store APIs to recover the original opaque command identity,
receipt, record revision and journal evidence without duplicate acceptance. Local
receipt recovery succeeds with the standby still absent, explicitly demonstrating
that it is not a replicated-durability certificate. New write success is checked
after the required synchronous standby is restored. Setup and fault selection use
bounded observed checkpoints, not guessed sleeps.

The independent protocol proxy in `postgres_store.rs` additionally injects structured
warnings before `CommandComplete` and between it and `ReadyForQuery`, using coalesced
and fragmented writes. It checks localized display severity, missing structured
severity, prior/idle warnings, benign notices and notifications, plus warning/lost-ACK
completion of initialization and opening. Explicit deferred-constraint rollback
remains known failure and permits connection reuse.

These are native-store acknowledgment tests. Two processes in one container do not
qualify independent host failures, primary/standby promotion, complete runtime
continuation, provider effects or stale workers. The host's selected policy remains
to stop protected writes until required synchronous redundancy returns; no preceding
health check or recovered local receipt substitutes for that policy. See the
[public storage boundary](runtime-guide.md#choose-and-provision-storage).

The ordinary Rust suite includes every E2E, crash, and stress campaign. The retained
Node tests independently exercise documentation, coverage, and discovery helpers:

```console
cargo test --workspace --all-features --locked
node --test tools/validate-docs.test.mjs tools/coverage.test.mjs tools/discover-mcp.test.mjs
```

To reproduce the primary CI coverage measurement:

```console
rustup toolchain install 1.98.0 --profile minimal --component llvm-tools-preview
cargo +stable install cargo-llvm-cov --version 0.9.1 --locked
mkdir -p target/coverage
cargo +1.98.0 llvm-cov clean --workspace
cargo +1.98.0 llvm-cov --workspace --all-features --all-targets --locked --no-report
HTLK_TEST_BACKEND=postgres cargo +1.98.0 llvm-cov --workspace --all-features --all-targets --locked --no-report
cargo +1.98.0 llvm-cov report --workspace --json --output-path target/coverage/coverage.json
cargo +1.98.0 llvm-cov report --workspace --html --output-dir target/coverage
node tools/coverage.mjs target/coverage/coverage.json --check tools/coverage-thresholds.json
```

For branch coverage:

```console
rustup toolchain install nightly-2026-10-20 --profile minimal --component llvm-tools-preview
mkdir -p target/coverage
cargo +nightly-2026-10-20 llvm-cov clean --workspace
cargo +nightly-2026-10-20 llvm-cov --workspace --all-features --all-targets --locked --branch --no-report
HTLK_TEST_BACKEND=postgres cargo +nightly-2026-10-20 llvm-cov --workspace --all-features --all-targets --locked --branch --no-report
cargo +nightly-2026-10-20 llvm-cov report --workspace --json --output-path target/coverage/coverage.json
node tools/coverage.mjs target/coverage/coverage.json --check tools/coverage-branch-thresholds.json
```

Use separate `CARGO_LLVM_COV_TARGET_DIR` directories if keeping stable and nightly
profiles simultaneously. The default coverage command clears old profiles.
For backend accumulation, clean once before the first run and use `--no-report`
for both runs. The pinned collector implicitly preserves profiles with that flag;
explicitly combining it with `--no-clean` is rejected. Export the combined report
only after both backend runs succeed.
`cargo llvm-cov report` exports additional formats from the same run without
executing tests again. Include `--workspace` when exporting reports.

Doctests run in the ordinary workspace suite. The stable coverage collector's
`--all-targets` measurement covers unit, integration and example test targets;
it does not instrument doctests.

## Deep scenarios

[`tests/deep_e2e.rs`](../tests/deep_e2e.rs) runs compiled-graph scenario matrices:

| Campaign | Evidence |
| --- | --- |
| All four MCP operation categories | Source compilation, native admission, durable SQLite, Actix workers and the native adapter over stdio, HTTP JSON and HTTP SSE. Includes paginated discovery, Unicode, present null, normalized binary resource contents, prompt data and protected artifacts. |
| Hostile peers | Identity/descriptor drift, missing operations, repeated pagination cursors, duplicate JSON members, wrong response IDs, correlated RPC errors, explicit tool errors and output-schema violations. Asserts dispatch counts, delivery-aware classifications, unpublished outputs and journal reconstruction. |
| Independent branch oracle | Every four-node activation mask under one, two and four workers. Checks each present/absent public output and full replay. |
| Worked decision brief | Both standalone and modular source, acceptance at review one/two/three and all-rejected fallback, over native HTTP JSON and SSE. Checks exact 4/6/8-call bounds and output values. |
| Repeated joins | Executes one through four preserved operand implementations, checking nested output transformations, scope counts and replay. |
| Exact-action approvals | Authenticated allow/deny, wrong request/kind, duplicate and conflicting disposition keys, terminal history, zero dispatch before approval and immutable disposition labels over every transport. |
| Native cancellation | Observes the actual in-flight request and protocol cancellation notification, preserves spent/ambiguous accounting and replays the terminal result. |
| Non-tool protocol failures | Invalid binary resources and prompt roles fail over all three transports, cannot publish graph outputs, and cannot impersonate tool inference sources. |

The independent wire peer is
[`tests/support/mcp_peer.mjs`](../tests/support/mcp_peer.mjs). It uses Node's
HTTP/JSON implementation, records requests, and emits raw malformed responses.
The Rust harness in [`tests/support/e2e.rs`](../tests/support/e2e.rs) verifies
authoritative record families through two-entry journal/record pages. Polling is
bounded and retries the explicitly transient fenced-snapshot inspection result.
Unexpected inspection failures remain failures.

[`tests/runtime_mcp_sessions.rs`](../tests/runtime_mcp_sessions.rs) additionally
executes stateful browser and sandbox sequences against session-local stdio/HTTP/
SSE peers. It verifies concurrent-run isolation, fresh-session negative controls,
sticky session loss, ownership takeover and terminal/shutdown cleanup. The
[MCP guide](mcp-guide.md) documents the retained opt-in runners.

[`tests/runtime_crash.rs`](../tests/runtime_crash.rs) kills real worker processes
at four observed checkpoints: response persistence before acceptance, an unsafe
in-flight dispatch, an open typed wait, and committed loop feedback followed by
the next wait. A fresh runtime opens the same database with a higher fence and
**no MCP adapter**. It verifies local response acceptance or effect uncertainty,
same wait/definition/input identities, final values, call counts and full replay.
A readiness marker follows durable initialization; checkpoint selection does not
depend on guessing a sleep duration. Killed processes may not flush LLVM counters;
the existing graceful checkpoint tests and recovering parent cover those paths.

[`tests/runtime_stress.rs`](../tests/runtime_stress.rs) starts 72 distinct runs
through 144 competing host starts under one/two/four-worker configurations. Two
independent SQLite connections and execution engines contend for authority. The
campaign checks one run per idempotency key, exact output values, immutable
terminal outcomes, conflicting-key rejection and replay from the other connection.

[`tests/runtime_recovery.rs`](../tests/runtime_recovery.rs) additionally rejects
scope/invocation/wait/accounting and recorded MCP request/response corruptions,
including independently rehashed normalization records and protected inspection.
Corrupt checkpoints cannot publish output artifacts or authorize redispatch.

## Coverage-directed boundary suites

- Compiler tests cover complete closed bundle/join/catalog ingress, structural
  mutations, package and module limits, import diamonds, graph roles, library
  selection, all export kinds, UTF-8 spans, every UTF-8 truncated prefix, lexical
  escapes, malformed expressions/operations, policy/report ceilings and diagnostic
  ordering. Accepted unused catalog mutations preserve executable identity.
- Executable tests mutate every canonical record family and assert exact native
  value/CBOR round trips for every accepted mutation. Policy fields have independent
  range/shape tests; public errors retain redacted typed causes.
- Analyzer tests cover schema constants, alternatives, tuples, open members,
  presence, runtime obligations and stable diagnostic/source-chain families.
- Runtime tests add scalar comparison and actual-type Cartesian products, malformed
  accepted artifact/source metadata, cache configurations, historical reply keys,
  native callback forwarding with one shared meter, and typed failure records.

These supplement the [conformance map](#conformance-map),
exhaustive binding/cycle oracles, codec vectors and controlled-stack tests.

## Coverage-directed recommendations

The annotated reports retain every remaining production gap. The highest-value
follow-ups are additional schema/generic inference combinations, callback variance
and budget failures, approval/reservation checkpoint corruption, policy changes at
additional execution boundaries, and less-common extension/retention failure paths.
Some residual locations are allocation-failure handlers, unreachable assertions,
or error-propagation spans whose failure is prevented by earlier validation; keep
their status distinct from untested reachable behavior when reviewing the report.

New tests should establish independent values, failure classifications, durable
invariants or ordering guarantees. Keep the genuine E2E and fault-injection
assertions as well as the coverage numbers. Review any native source edits against
the existing source-derived identity workflow and independent fixture checker.
Tests never regenerate golden fixtures automatically.

## CI and releases

The reusable [`coverage.yml`](../.github/workflows/coverage.yml) runs both complete
coverage suites on **every PR and main push**, and during release validation.
Each mode runs SQLite and PostgreSQL in parallel, including all E2E, subprocess
crash and bounded stress campaigns. CI compares the built target lists and merges
the two indexed LLVM profiles before checking thresholds. Both backends use the
same build flags, so only SQLite uploads the coverage maps. Intermediate evidence
expires after one day. Reports upload even after a test failure when both sets
of evidence are available. Release publishing depends on both ordinary validation
and coverage.

Coverage validation rejects missing/malformed/duplicate core measurements, new
unconfigured production crates, invalid baseline configuration and absent branch
instrumentation. CI and releases use `--check` to enforce percentage floors.
Uncovered-line counts are diagnostic. Node tests also exercise CLI
failure statuses and the facade's transition from reexports to executable code.

## Documentation checks

`node tools/validate-docs.mjs` checks local file links and heading anchors across
tracked/new Markdown, excluding fenced code. Its Node tests cover link resolution,
duplicate heading slugs, code fences, and missing anchors. It does not fetch external URLs.

`node specs/validate-specs.mjs` checks the EBNF copy, fenced HTLK syntax, JSON examples,
diagram captions, standalone/modular correspondence, source-package digests, and
CDDL reference closure. It does not type-check examples or fully validate CDDL
instances. `tests/documentation.rs` separately compiles complete guide programs and
checks their independently observed outputs, parser/grammar ordering, and documented
failure spellings against the public API. The spec checker also verifies complete
failure-code table coverage against runtime source. Rustdoc examples run as doctests; the facade includes the
detailed API reference specifically for that purpose.

## Conformance map

The normative cases are in [runtime §17](../specs/runtime-spec.md#17-required-conformance-scenarios).
The following suites establish observable invariants with real compiler-produced
envelopes, independent admission, SQLite, and execution workers where applicable.
Test-source references describe coverage; CI artifacts establish results for a commit.

| Contract | Regression evidence |
|---|---|
| All guards settle before source selection; late conflicts cannot dispatch | `tests/runtime_execution.rs`, `tests/runtime_conformance.rs`; exhaustive independent three-candidate oracle in `crates/htlk-runtime/tests/binding.rs`. |
| Optional absence, present null, skipped/failed selected sources, zero-input false guards | `tests/runtime_conformance.rs`, `tests/runtime_runs.rs`, crate record/binding tests. |
| Guarded fallback, required unexported effects, final-next checks and loop bounds | `tests/runtime_execution.rs`, `tests/runtime_conformance.rs`, `tests/runtime_deadlines.rs`. |
| Standalone/modular equality, scope depth 3, expanded-node bound 34 | `tests/compiler.rs`; package pins, visibility, cycles, and inspection in compiler tests. |
| Decision-brief acceptance at review one/two/three, rejection fallback, schema/retrieval failure and stop | `tests/runtime_mcp.rs`; native HTTP/SSE standalone/modular cases in `tests/deep_e2e.rs`. |
| Current policy, labels, protected projection/absence, lazy unused reads | `tests/runtime_boundaries.rs`, `tests/runtime_influence.rs`, `tests/runtime_reply_labels.rs`. |
| Independent registration, exact profile, producer trust, immutable artifacts | `tests/runtime_registration.rs`, `tests/runtime_artifacts.rs`; crate verified/type tests and independent identity fixtures. |
| Duplicate replies, terminal no-op receipts, atomic denial and commit-time expiry | `tests/runtime_waits.rs`, `tests/runtime_alignment.rs`, `tests/runtime_deadlines.rs`. |
| Parked input and approval cancellation without a grant, restored capacity and terminal precedence | [Suspended waits](../tests/runtime_waits/suspended.rs), [approval scenarios](../tests/runtime_mcp.rs), [grant tests](../crates/htlk-runtime/src/execution/processing/tests.rs). |
| Local shutdown acknowledgement while a worker remains live; repeatable confirmation | [Execution lifecycle tests](../crates/htlk-runtime/src/execution/discovery/tests.rs). |
| Old approval generations, exact arguments and stable deduplication keys | `tests/runtime_mcp.rs`, `tests/runtime_delivery.rs`, native approvals in `tests/deep_e2e.rs`. |
| All MCP operation categories, strict hostile ingress, transport/session ownership | `tests/deep_e2e.rs`, `tests/mcp_wire_results.rs`, `tests/runtime_mcp_sessions.rs`, crate transport tests. |
| Extraction, independent assessments, protected errors, no-call inference, explicit adoption | `tests/runtime_mcp_results.rs`, `tests/runtime_mcp_data.rs`, `tests/mcp_content_library.rs`; crate extraction/normalization/inference tests. |
| Response-recorded recovery without adapter, unsafe intent ambiguity, preserved waits/loop feedback | `tests/runtime_recovery.rs`, process-kill checkpoints in `tests/runtime_crash.rs`. |
| Extension during a live call, unchanged identities, adopted reservations and atomic planning reply | `tests/runtime_extension.rs`, repeated joins in `tests/deep_e2e.rs`. |
| Empty/selected engine scope, unrelated overdue-run exclusion, restart attachment | `tests/runtime_scope.rs`, attached crash recovery in `tests/runtime_crash.rs`. |
| Protected logical/source/history views, causal diagnostics and synthetic joins | `tests/runtime_inspection.rs`, `tests/runtime_sources.rs`, `tests/runtime_alignment.rs`. |
| Saved audit promises, immutable tombstones, shared bytes, expired-ID nonrevival | `tests/runtime_retention.rs`. |
| Transaction rollback, fences, CAS/finality, incompatible schema rejection, bounded replay/outbox | SQLite unit tests in `crates/htlk-runtime/src/store*.rs`; integration replay and stress suites. |
| Committed historical pins, frozen headers/records, initialization/rollback boundaries, independent feeds, expiry without byte holds | `crates/htlk-runtime/src/store/inspection/tests/`, shared SQLite/PostgreSQL contracts and independent journal reconstruction. |
| Current discovery/structure/content decisions, token scope, authored vs recorded relations, original reuse/loop/extension identities, cross-run artifacts and lazy bytes | `crates/htlk-runtime/src/inspection/tests/`; the facade doctests the public example in `docs/executable-api.md`. |
| Concurrent host reply cannot create false invariant failure; stable impossible states still fail | Deterministic interleavings and deadline negative controls in `crates/htlk-runtime/src/execution/step/tests.rs`. |

MCP HTTP authentication is qualified by
`cargo test -p htlk-runtime --test mcp_auth`. Its independent Node resource/AS peer
checks OAuth/OIDC discovery priority, S256, registration authentication methods,
callback/state/resource/issuer validation, refresh rotation and interruption, scope
step-up, trust/byte/time/loop bounds and secret isolation. Native client campaigns
refresh credentials on every POST/control/GET/resumption/DELETE, reject conflicting
static headers before send, retain structured acquisition/challenge concerns, and
prove that authentication and SSE resumption never automatically replay an
effectful POST. The test imports the exported production API directly.

## URL elicitation qualification

The focused URL elicitation campaigns are:

```console
cargo test -p htlk-runtime --test mcp_url_interactions --test mcp_url_live --test mcp_callbacks
```

They cover independent SQLite connections/reopen, owner/epoch fencing, competing
responders, callback-response/completion races, atomic URL-required lists, and exact
original error retention. The independent Node peer exercises stdio, HTTP JSON with
idle GET SSE, and coalesced POST SSE frames. Interactive and polling frontends use
the same authenticated APIs. Peer counters verify zero URL/metadata fetches and
zero automatic retries; events disclose opaque local identities only.

POST SSE qualification ends after the matching response and complete frames in its
current received chunk. `mcp_client_sessions` deliberately splits a trailing event
across that boundary and verifies that it is not reported as delivered. This is not
qualification of ongoing post-result stream reception; MCP recommends server stream
termination after the response. Idle GET reception is qualified independently.

## Experimental task qualification

```console
cargo test -p htlk-runtime --test mcp_tasks --test mcp_task_receiver
cargo test --test runtime_mcp_callbacks
```

These tests import the exported production APIs directly. Independent Node peers
exercise stdio, HTTP JSON with idle GET, and POST SSE. Receiver campaigns use one
execution worker while get/list/result/cancel progress, replay acceptance and simulate
lost HTTP acceptance without another model call. SQLite campaigns use independent
connections, inject a failed terminal write, race completion/cancellation, reopen
all connections, and verify original bytes and uncertain accounting independently.
Outbound campaigns retain intent/acceptance/final evidence across client restart and
prove one task creation after a lost ACK. Runtime campaigns compile task-required
tools and verify final normalization and real ancestor-accounted callback origins
after the create RPC ended, including HTTP callbacks on the idle GET stream.

Sampling qualification uses `cargo test -p htlk-runtime --test mcp_sampling --locked`
and `cargo test --test runtime_mcp_callbacks --locked`. Independent Node peers observe
multimodal tools/context, advisory hints versus actual routing, native child operations,
tool-result continuations and lost HTTP reply acceptance. SQLite reopen verifies
operation claims, original native bytes, known completion reuse and unknown-versus-zero
usage. Runtime campaigns check every real ancestor and sequential budget exhaustion;
an independent Node SQLite reader checks late native results after a dropped waiter.

## Historical inspection qualification

With the disposable PostgreSQL connection configured as described above:

```console
cargo test -p htlk-runtime --all-features --lib inspection::tests
cargo test -p htlk --all-features --doc
```

The tests import the public service and independently observe policy revocation,
frozen old facts after new writes, explicit refresh, scoped token round trips and
separate authored/recorded selections. They remove the value-byte table to prove
structural navigation and denied content do not fetch blobs. Cross-run artifact
references recheck both runs and current grants. Metadata survives expiry/collection;
old pins still enforce current byte expiry. Store tests compare version projections
with independent journal reconstruction, inject publication failures, hold an
uncommitted writer, and check physical PostgreSQL commits across domain savepoints.
Two feed consumers and outbox acknowledgment exercise independent resume positions.
These are read-only history tests, not execution replay or provider qualification.

`cargo test -p htlk --all-features --locked --test runtime_upstream_postgres`
checks host absolute admission under advisory lock contention and real COMMIT
acknowledgment loss. It also kills a graph worker after the host commits the
correlated reply but before the native response checkpoint, then checks successor
recovery, exact output and provider-call count, and late/rejected evidence.

## Workflow inspection and host commands

Run the [native inspection scenarios](../tests/runtime_native_inspection.rs)
and host command suites on SQLite, then repeat against the disposable
PostgreSQL service from [local setup](#running-locally):

```console
cargo test --locked --test runtime_native_inspection --test host_input_wait --test runtime_waits --test runtime_mcp
HTLK_TEST_BACKEND=postgres cargo test --locked --all-features --test runtime_native_inspection --test host_input_wait --test runtime_waits --test runtime_mcp
```

The inspection host compiles the [workflow examples](workflow-inspection.md#run-the-examples),
checks pinned results and current grants, then exercises reopen and replay
without fresh inspection authority. Count accepted artifacts rather than
policy calls: an uncommitted observation can repeat after fence loss.
The [compiler tests](../crates/htlk-compiler/src/tests/observations.rs)
and [executable tests](../crates/htlk-executable/tests/inspection.rs)
cover source and wire admission separately.

The `host_input_wait` suite exercises the public
provider-free typed wait across store reopen, including exact original bytes,
accounting and receipt lookup without a running engine.
The [contract](../tests/host_input_wait/contract.rs) imports only `htlk` and
Actix; a standalone host can supply the compiled graph, linked registry and
independently opened stores to `start`, `finish` and `reconcile`.

## Native identity and fixtures

For standard library changes, run `cargo test -p htlk --test standard_library --locked`
and `cargo test -p htlk-runtime --test standard --locked`. Regenerate the signature
reference explicitly when changing signatures:

```console
cargo run -p htlk-runtime --locked --example standard_library -- reference > docs/function-signatures.md
```

Native implementation identities hash explicit source contributions, package-owned
model/analyzer contributions, pinned dependencies, and the MCP schema asset. Review
the Rust manifests in `crates/htlk-executable/src/implementation.rs`,
`crates/htlk-analyzer/src/implementation.rs`, and
`crates/htlk-runtime/src/native/mod.rs` alongside the independent explicit lists
and hash framing in `tools/validate-executable-fixtures.mjs`.

Adding/removing/relocating a covered Rust module or changing its bytes, including
inline rustdoc, can change native identities. Markdown content included from an
unchanged Rust path is not itself an explicit source contribution. Never refresh a
golden just to conceal an unexplained mismatch.

Inspection implementation contributions include the `store/inspection/` modules,
their SQL schema, and the `inspection/` implementation modules in
the same order in both source lists. Check the explicit lists even for tests:
`store/tests.rs`, `store/postgres/tests.rs` and `store/artifacts/tests.rs`
are hashed. Including a file does not automatically include its submodules.
A changed native profile changes compiled executable fingerprints;
source package/module pins depend on source bytes and do not change merely because
the compiler's selected native profile changed.

After reviewing an intentional implementation change:

```console
cargo run -p htlk-runtime --example native_fixture --locked
```

Review the printed envelope/profile and update `native-empty.hex` from that output,
using the explicit generator's write mode after review, then run the checkers:

```console
cargo run -p htlk-runtime --example native_fixture --locked -- --write
node tools/validate-executable-fixtures.mjs
cargo test -p htlk-runtime --test verified --test identity --locked
```

Tests consume fixed goldens and must never regenerate them. The independent runtime
identity vectors remain fixed unless their specified preimages change. The fixture
[README](../crates/htlk-runtime/tests/fixtures/README.md) describes their formats.

Source package fixtures deliberately contain both files and captured bundle strings.
After intentionally editing module source, explicitly regenerate snapshots and exact pins:

```console
node specs/regenerate-module-example.mjs --write
node specs/validate-specs.mjs
cargo test --test compiler --locked
```

Without `--write`, the generator prints the proposed bundle. Tests compare disk
sources, manifests, bundle contents, digests, and compiled-byte equivalence. They
never silently repair drift.
