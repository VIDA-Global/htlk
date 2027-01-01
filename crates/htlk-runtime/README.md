# htlk-runtime

Execute checked HTLK Draft 0.1 workflows with durable SQLite execution, fenced Actix
supervision, explicit host policy, and bounded MCP connections over stdio and
Streamable HTTP JSON/SSE. Pure expressions and prompt rendering use native Rust;
the runtime embeds no scripting engine.

## Host lifecycle

Link a subset or all standard libraries before constructing the runtime:

```rust
use htlk_runtime::{NativeRegistry, StandardLibrary};
let mut registry = NativeRegistry::new(&Default::default())?;
let list = registry.link_standard_library(StandardLibrary::List)?;
let all = registry.link_all_standard_libraries()?;
assert!(all.bundle_digest().is_some());
registry.verify_library(&list)?;
# Ok::<(), htlk_runtime::NativeRegistryError>(())
```

1. Build a `NativeRegistry`, link your policy and required pure libraries, and
   compile with the same profile, policy, manifests, and default native schema options.
2. Construct `Runtime` from the execution store, immutable registry, `RuntimePolicy`,
   finite codec limits, and admitted-cache capacity. Attach its `DataStore` for new work.
3. Supply authenticated `HostContext` and call `register_graph` with executable
   bytes. Runtime independently verifies authoritative bytes and producer trust.
4. Call `start_run` with explicit inline/artifact inputs and an idempotency key.
5. Launch `ExecutionEngine` inside an Actix system and select the intended runs.
6. Inspect progress, answer waits/approvals, and read accepted output artifacts.

Choose `ExecutionScope::Attached` for request-scoped hosting, then call
`engine.attach_run(&run_id).await?` after durable admission or loading the saved run.
It starts empty and leaves unrelated runs untouched. `ExecutionScope::All` is the
default for intentional store-wide hosting. Attachment grants no authority and
resets no deadlines or usage. `max_attached_runs` bounds lifetime selection;
`max_runs` independently bounds concurrent coordination.

Only one engine may attach to a runtime at a time. `shutdown()` acknowledges
a stop request; await `shutdown_and_confirm()` for local worker termination.
Durable leases can outlive local workers. Cancellation is a separate authenticated operation.
Use `reconcile_reply` or `reconcile_approval` to check exact retained receipts
without an engine. For active-work accounting install `Runtime::with_processing_budget`
before launch. A bounded local batch uses one processing grant. Keep
`pure_batch_steps` at one for a separate grant per decision.
Historical identical commands return immutable receipts, not repeated effects.
Native hard external token/cost budgets are unsupported and rejected before affected
work starts. Cross-process active-command forwarding belongs to the host.

The repository's `docs/runtime-guide.md` provides the complete host lifecycle;
`examples/runtime_workflow.rs` is runnable without credentials. `docs/mcp-guide.md`
covers adapters, sessions, results, evidence, and explicit schema adoption.

## Storage backends

For new deployments use one `ExecutionStore` per runtime. All of its runs share
one SQLite file. The default `sqlite` feature also supports a separate SQLite
`DataStore`. Add `postgres` to use PostgreSQL for management instead. Both
features are forwarded by `htlk`.

```no_run
#[cfg(feature = "sqlite")]
async fn provision(
    registry: std::sync::Arc<htlk_runtime::NativeRegistry>,
    policy: std::sync::Arc<dyn htlk_runtime::RuntimePolicy>,
) -> Result<htlk_runtime::Runtime, Box<dyn std::error::Error>> {
    use htlk_runtime::{Runtime, store::{DataStore, ExecutionStore}};
    let data = DataStore::open_sqlite("management.sqlite", Default::default()).await?;
    let local = ExecutionStore::initialize("runtime-a.sqlite", Default::default(), &data).await?;
    Ok(Runtime::new(local, registry, policy, Default::default())?.with_data_store(data)?)
}
```

For PostgreSQL management use `DataStore::initialize_postgres` on a dedicated
schema and `DataStore::open_postgres` thereafter. On restart, recover the
original file with `ExecutionStore::open`. Accepted runs use their local
executable pins, even without a management connection. Reattach the original
management namespace to register, start or extend work. Keep all operations
that share artifact references, MCP accounting or quotas on the same owner.

### Combined store compatibility

Existing deployments can continue using `SqliteStore` or `PostgresStore`.
Those layouts keep registration and execution together and cannot be opened
as split stores. A PostgreSQL-only dependency for a combined deployment can use:

```toml
htlk-runtime = { version = "0.3.0", default-features = false, features = ["postgres"] }
```

This host-construction helper compiles without contacting a database during doctests:

```no_run
#[cfg(feature = "postgres")]
async fn postgres_store() -> Result<htlk_runtime::store::Store, Box<dyn std::error::Error>> {
    use htlk_runtime::store::{PostgresConfig, PostgresStore, StoreConfig};
    let mut settings = PostgresConfig::new(std::env::var("HTLK_DATABASE_URL")?);
    settings.schema = "htlk".into();
    let store = PostgresStore::initialize(settings, StoreConfig::default()).await?;
    Ok(store.into())
}
```

`PostgresStore::initialize` initializes an empty dedicated schema or opens its
recognized layout. `PostgresStore::open` requires existing compatible state and
creates no objects. Both the runtime and `McpClientPersistence` accept the concrete
PostgreSQL handle directly and share its actual worker when cloned. PostgreSQL 16
and 18 are qualified by complete backend campaigns. Use a writable UTF-8 primary
with fsync enabled; connections require verified platform TLS unless explicitly
configured with `sslmode=disable`. Clones share one bounded connection worker;
independent opens create independent connections. Independent runs can progress
concurrently. Writers serialize per run, and journaled transactions serialize
inspection publication per schema. Select lease/workflow timeouts for database and
provider latency. The runtime guide covers provisioning, durability and recovery.

## Admission and enforcement

`verify_executable` decodes the canonical envelope/document, matches host-selected
policy and complete library manifests, and recomputes semantic analysis. It does
not trust serialized compiler reports. `verify_executable_owned` retains an
`Arc<NativeRegistry>` and returns a `Send + Sync` owned verified handle for actors
and caches. Both prepare schemas using `NativeSchemaOptions::default()`.

`VerifiedExecutable::evaluate` selects an authored expression by `ScopeUse` and
`ExpressionSite`, enforcing retained inferred boundaries and actual-value checks.
Binding reducers are pure proposals; the coordinator applies authorization,
contracts, frozen manifests, and transactional publication. Actual-read influence
preserves labels through values, absence, outcomes, and lazy branches.

`Store` is trusted infrastructure, not the authenticated host API. SQLite file stores
use WAL/FULL synchronization; PostgreSQL uses native tables and durable transactions.
Both reject incompatible state without migration or deletion. Accepted artifacts preserve typed content identity separately from producer
provenance; staged bytes become readable only after atomic metadata/output acceptance.
`read_artifact` authorizes metadata before loading and checking bytes.

Recovery verifies exact origins and checkpoints, resumes recorded responses without
MCP recall, and rejects unsafe ambiguous replay. Additive extension preserves old
work and adopts usage/reservations. Protected source reports and retention tombstones
remain separate from executable meaning. `docs/runtime-internals.md` records private
checkpoint/storage invariants; `docs/testing.md` maps contracts to regression suites.

## Read-only historical inspection

To inspect from a workflow, opt in with `Runtime::with_inspection_policy`.
The policy must implement `workflow_labels` with a conservative nonempty
classification for each permitted query. The default denies workflow reads.
`inspect.open_snapshot(caller)` pins the executing run. Accepted observations
replay from durable artifacts. See `docs/workflow-inspection.md` for runnable
examples and `specs/inspection-reference.md` for query ports and selectors.

`Inspector` takes a `Store` and application-supplied `InspectionPolicy`, with no
engine or native registry. Trusted `InspectionContext` selects active/completed
runs or the host-established caller run. Current discovery, structure and content
decisions apply on every operation; encoded references and cursors grant no access.
Snapshots pin actual committed runtime facts and refresh explicitly. Typed relations
separate authored possibilities from recorded selections; original identities survive
reuse, loops and extension. Selected content is separate from structural navigation.
`read_original_artifact` returns verified stored bytes under current artifact
content permission; `read_content` can return the decoded value.

Historical headers, records, artifact metadata/tombstones and journal bounds are
pinned. Mutable MCP adjuncts and source attachment inventories are excluded. Pins
do not hold bytes or freeze authorization: selected artifact reads honor current
expiry. Independent change cursors support application-owned indexes without sharing
outbox acknowledgments. Search, sharing, identity and tenancy remain application work.
See `docs/runtime-guide.md` and the doctested example in `docs/executable-api.md`.

## Focused evaluation

```rust
use htlk_executable::{Expression, ExpressionContext, ScalarLiteral, EvaluatorLimits,
    cbor::{Limits, Value}};
use htlk_analyzer::ExpressionTypeEnvironment;
use htlk_runtime::{CheckedExpression, EvaluationFrame, EvaluationValue};

let limits = Limits::default();
let policy = EvaluatorLimits {
    max_expression_depth: 64, max_value_bytes: 65536, max_collection_visits: 10000,
    max_regex_bytes: 1024, max_regex_compiled_bytes: 4096,
    max_output_bytes: 65536, max_steps: 100000,
};
let expression = Expression::literal(ScalarLiteral::Integer(42));
let declarations = ExpressionTypeEnvironment::default();
let checked = CheckedExpression::new(&expression, ExpressionContext::Eval,
    &declarations, None, &limits)?;
let result = checked.evaluate(&EvaluationFrame::default(), None, &policy)?;
assert_eq!(result.value, EvaluationValue::Present(Value::Integer(42)));
# Ok::<(), Box<dyn std::error::Error>>(())
```

Native callbacks remain static capabilities rather than application values.
`NativeCallContext` routes checked callbacks through the linked registry and shared
meter. Schema validation retains the backend's actual supported limits; static
analysis does not manufacture a whole-validation fuel or deadline guarantee.

The repository's `docs/executable-api.md` contains detailed doctested cross-crate
examples. Source-derived implementation identity and fixture maintenance are
documented in `docs/testing.md`.

Licensed under the Apache License, Version 2.0.
