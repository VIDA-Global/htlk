# Inspect HTLK runs from a workflow

Use `inspect.open_snapshot(caller)` to see the current run at a committed
boundary. Use `inspect.open_snapshot()` with an edge to `inputs.run_id` to
select another run in the same store. A pin taken while a run is running
still shows that state after completion. `inspect.refresh_snapshot()` returns
another pin and leaves the first one usable.

Use the [native inspection reference](../specs/inspection-reference.md) to look
up exact input and result types, record families, and directed relations.

## Run the examples

The [integration host](../tests/runtime_native_inspection.rs) compiles the
following files, registers their executable bytes, starts real runs and checks
the results. From the repository root run:

```console
cargo test --locked --test runtime_native_inspection
```

| Workflow | What to try |
|---|---|
| [Self](../examples/inspection/inspect_self.htlk) | Select the running root and read its first history event at the same pin. |
| [Compare](../examples/inspection/inspect_run.htlk) | Supply `completed` and `active` run IDs. Compare both with the caller and its refreshed position. |
| [Diagnose](../examples/inspection/inspect_history.htlk) | Supply a failed `run_id` and small `page_size`. Inspect invocation status and event sequence. |
| [Trace](../examples/inspection/inspect_relationships.htlk) | Supply an artifact `reference`. Resolve its original pin and follow `provenance` to the producer. |
| [Artifact](../examples/inspection/inspect_artifact.htlk) | Supply a `pin`, matching artifact `reference` and `max_bytes`. Compare selected content and verified original bytes. |
| [Typed artifact](../examples/inspection/inspect_typed.htlk) | Supply a `pin` and integer artifact `reference`. Read `result.data` without a JSON round trip, even for integers above 2⁵³. |
| [Changes](../examples/inspection/inspect_changes.htlk) | Supply `page_size`. Save `page.next` as `after`; reuse `page.position` as `through` for a fixed upper bound. |

## Configure the host

1. Compile native-only sources with `compiler.compile_source(source, &MCPCatalogInputs::empty())`.
2. Before launching the engine, call `runtime.with_inspection_policy(policy)`.
   The [checked Rust example](executable-api.md#enable-workflow-inspection)
   limits structural reads to approved runs. An existing Rust Inspector policy
   denies workflow calls until it implements `workflow_labels`. The runtime
   supplies the authenticated scope context and the executing lease's run ID.
   A target ID is never the caller's identity.
3. Return a nonempty conservative label set for each permitted operation or
   `None` to deny. Cover existence, counts, omissions, positions, continuations,
   status and failures, even for an empty page. Include the sensitivity of
   authorized protection metadata. The runtime joins the classification with
   frozen inputs, control influence and selected result labels. Apply ordinary
   destination and viewer policy to all accepted artifacts.
4. Implement current `discover`, `structure` and `content` decisions separately.
   Discovery governs run listing and snapshot access. Navigation, history and
   changes also require structure. Content checks distinguish `Payload` from
   `ArtifactValue`; they can allow exact selections without structure. Neither
   self-selection nor any saved handle bypasses those decisions.

## Select and page

Use ordinary edges to the [fixed ports](../specs/inspection-reference.md#operations).
For example, `eval(record { kind = string }, { kind = "run" })` supplies
`select.inputs.entity`. For an exact runtime record use `kind = "record"`,
`family` and `id`. Record IDs come from inspection results, not node names.
`list_entities.inputs.kind` accepts `run`, `graph`, `definitions`, `events`
or a record family such as `invocation` or `artifact`. Authored dataflow is
possible routing; follow `selected_edge` or `selected_artifact` for evidence
of a recorded choice.

Use `page.next` as `cursor` with the **same** selectors and snapshot. For
the history example also pass `events.position` to `at` when resuming.
Only absent `next` indicates exhaustion. An empty page may still advance.
Change offsets are separate from query cursors and always return a resumable
`next`. Restrict changes with `through` to avoid following the observing run's
own later commits indefinitely.
At a fixed upper bound, stop when `next` equals the `after` token you supplied.

The default request examines one candidate. The configured store caps pages
(default inspection ceiling 4096), content (default 64 MiB) and codec size.
Reference and cursor tokens are bounded to 16 KiB or the smaller codec limit.
Each node performs a single selection or page under normal execution limits
and the current processing grant.

## Content, failures and replay

`read_content` takes `kind = "payload"` or `"artifact_value"`. Available
`data` is canonical CBOR in a native byte string. To use the decoded value
directly, write e.g. `selected = inspect.read_content(integer)` and omit the
`kind` edge. This form requires `ReadArtifact` operation permission and
`ArtifactValue` access. The annotation checks the result without converting it.
`read_original_artifact` returns unchanged bytes only while retained and
unexpired, after length, storage digest, canonical decoding and typed digest
checks. The `protection` field carries canonical
labels and optional artifact metadata. A snapshot does not extend retention.
Check `availability` before reading optional fields: `expired`, `not_retained`
and `too_large` omit data. Reduce page size for oversized pages. Never treat
`E_DIGEST` as ordinary absence.

Unknown names, extra options, incorrect bindings and incompatible types fail
compilation. `E_INPUT` includes invalid bounds, selectors and incompatible
tokens. `E_POLICY` covers disabled inspection, denial and hidden or missing
targets. `E_BUDGET` covers exhausted processing or response capacity.
There is no retry option. A crash before acceptance can cause a fresh
authorized read of the same inputs; supply an explicit historical position
when that boundary must be fixed. Once accepted, normal artifact and invocation
records reconstruct the observation without querying the target again.

## Migrate from htlk-mcp

Replace each inspection-specific tool node and its arguments edge. For example,
these node fragments show the change for self-inspection:

```text
pin = call(mcp.tool("inspection", "open_snapshot"))
```

```text
pin = inspect.open_snapshot(caller)
```

| External tool | Native node |
|---|---|
| `list_runs` | `inspect.list_runs()` |
| `open_snapshot` | `inspect.open_snapshot()` or `inspect.open_snapshot(caller)` |
| `refresh_snapshot` | `inspect.refresh_snapshot()` |
| `list_entities` | `inspect.list_entities()` |
| `inspect_entity` by reference | `inspect.inspect_entity()` |
| `inspect_entity` by exact ID | `inspect.select()` |
| `follow_relations` | `inspect.follow_relations()` |
| `read_content` | `inspect.read_content()` |
| `read_history` | `inspect.read_history()` |
| `read_changes` | `inspect.read_changes()` |
| `resolve_reference` | `inspect.resolve_reference()` |
| Verified original artifact bytes | `inspect.read_original_artifact()` |

Bind typed inputs directly instead of building JSON arguments. Read
`outputs.value` directly instead of extracting an MCP result envelope.
Remove inspection descriptor generation, catalog entries, transport setup,
server processes and base64 conversion. Transfer identity, grants and result
classification to the embedding application first. Keep MCP configuration
for unrelated tools and for external clients that need interoperability.

Source and envelope formats remain `0.1`; the operation tag and exact native
profile change the executable identity. Recompile sources and retain original
bytes for historical playback. No store migration is required.
