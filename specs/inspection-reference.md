# Native inspection reference

An `inspect` node makes one bounded observation in the executing runtime's
store. Bind ports with ordinary edges and read `outputs.value`. The operation
is selected at compile time. See the [workflow guide](../docs/workflow-inspection.md)
for runnable examples and the [runtime contract](runtime-spec.md#workflow-observations)
for authorization and acceptance.

## Operations

`?` marks an optional port or field; omission differs from null. Capitalized
names below abbreviate structural records, not built-in source types. Each
`Page` operation also takes `page_size?: integer, cursor?: bytes`. `ChangePage`
takes `page_size?: integer` and uses `after` instead of `cursor`. The wire name
is for executable readers; use the source form in workflows.

| Source | Wire name | Input ports | Value |
|---|---|---|---|
| `inspect.list_runs()` | `list_runs` | `run_id?: string, status?: string, fingerprint?: string, since_ms?: integer, until_ms?: integer` | `Page(Run)` |
| `inspect.open_snapshot()` | `open_snapshot` | `run_id: string, at?: Position` | `Snapshot` |
| `inspect.open_snapshot(caller)` | `open_caller` | `at?: Position` | `Snapshot` |
| `inspect.refresh_snapshot()` | `refresh_snapshot` | `snapshot: Snapshot` | `Snapshot` |
| `inspect.list_entities()` | `list_entities` | `snapshot: Snapshot, kind: string` | `Page(Entity)` |
| `inspect.select()` | `select` | `snapshot: Snapshot, entity: Selector` | `Entity` |
| `inspect.inspect_entity()` | `inspect_entity` | `snapshot: Snapshot, reference: bytes` | `Entity` |
| `inspect.resolve_reference()` | `resolve_reference` | `reference: bytes` | `Resolved` |
| `inspect.follow_relations()` | `follow_relations` | `snapshot: Snapshot, reference: bytes, relation: string` | `Page(Relation)` |
| `inspect.read_history()` | `read_history` | `snapshot: Snapshot, reference?: bytes` | `Page(Event)` |
| `inspect.read_changes()` | `read_changes` | `after?: bytes, through?: Position` | `ChangePage` |
| `inspect.read_content()` | `read_content` | `snapshot: Snapshot, reference: bytes, kind: string, max_bytes: integer` | `Content(bytes)` |
| `inspect.read_content(T)` | `read_artifact` | `snapshot: Snapshot, reference: bytes, max_bytes: integer` | `Content(T)` |
| `inspect.read_original_artifact()` | `read_original_artifact` | `snapshot: Snapshot, reference: bytes, max_bytes: integer` | `Content(bytes)` |

`list_runs` combines supplied filters. Status is `running`, `succeeded`,
`failed` or `cancelled`. The fingerprint selects the active executable at the
pin. Times are inclusive bounds on the header's last authoritative time in
epoch milliseconds, both nonnegative with `since_ms` ≤ `until_ms`.

`open_snapshot` defaults to the latest committed position. `caller` selects
the executing run even inside a task or loop. Refresh rechecks the old pin
and returns the latest view; the old pin remains valid. `inspect_entity`
requires a reference matching the supplied pin. `resolve_reference` restores
the original pin, including for a relation target in another run.

## Record shapes

| Record | Fields |
|---|---|
| `Position` | `namespace: string, number: integer` |
| `Snapshot` | `run_id: string, position: Position` |
| `Page(T)` | `position: Position, items: list(T), next?: bytes` |
| `ChangePage` | `position: Position, items: list(Change), next: bytes` |
| `Run` | `run_id: string, reference: bytes, status: string` |
| `Resolved` | `snapshot: Snapshot, entity: Entity` |
| `Relation` | `source: bytes, target: bytes, relation: string` |
| `Event` | `reference: bytes, sequence: integer, timestamp_ms: integer, event: string, protection: bytes` |
| `Change` | `reference: bytes, position: Position, cursor: integer, sequence: integer` |
| `Content(T)` | `availability: string, data?: T, protection?: bytes` |

`Entity` has required `reference: bytes, entity: Selector, protection: bytes`.
The remaining fields are optional and depend on the selected identity:

| Type | Optional fields |
|---|---|
| `string` | `run_status`, `status`, `event` |
| `integer` | `sequence`, `revision`, `iteration`, `extension_number`, `expired_at_ms`, `attempt_number`, `generation`, `deadline_ms` |
| `boolean` | `final_record` |
| `bytes` | `definition`, `scope_use` |

`protection` encodes original labels and optional artifact metadata as canonical
CBOR. `definition` encodes the executable, digest or null, definition selector
and canonical path. `scope_use` encodes `["root"]` or `["node", scope, node]`.
References, query cursors and change offsets are distinct opaque byte tokens.

## Selectors

For `select`, supply exactly `kind: string` and the fields for that kind.
All variant fields are optional in the common port type; the runtime checks
the exact combination. `executable` and `scope` are digest strings. Use the
returned `entity` selector to repeat a lookup at a compatible pin.

| `kind` | Additional fields |
|---|---|
| `run` | None |
| `graph` | `executable: string` |
| `scope_definition` | `executable: string, scope: string` |
| `node_definition` | `executable: string, scope: string, id: string` (local node name) |
| `edge_definition` | `executable: string, scope: string, id: string` (local edge name) |
| `record` | `family: string, id: string` (record ID) |
| `event` | `sequence: integer` (positive per-run journal sequence) |

For `list_entities`, `kind` instead selects `run`, `graph`, `definitions`,
`events` or one record family. Graph and definition listings cover the active
executable. `read_history` accepts a run, record or event reference; omit
the reference for the whole pinned journal.

### Record families

Use these strings for a record selector's `family` or a listing's `kind`:

- `scope`, `invocation`, `guard`, `binding`, `manifest`
- `attempt`, `response`, `wait`, `reply`, `approval`
- `reservation`, `usage`, `artifact`, `cancellation`, `extension`
- `loop`, `timer`, `observation`, `tombstone`

## Relations

`follow_relations` accepts one spelling below. Each result describes a directed
link. A recognized relation can have no applicable or visible targets.

| `relation` | Source → target |
|---|---|
| `authored_child` | Graph → scope definitions; scope definition → node and edge definitions |
| `authored_source` | Edge definition → potential source node or scope |
| `authored_destination` | Edge definition → potential destination node or scope |
| `definition_use` | Task or loop node definition → referenced scope definition |
| `execution_child` | Run → root scope; scope → invocations; invocation → nested scopes |
| `execution_parent` | Scope → parent invocation; invocation → scope; response → attempt; attempt, wait, reply or approval → invocation when recorded |
| `origin_executable` | Entity with a definition identity → original graph |
| `instance_of` | Runtime record with a definition identity → original definition |
| `attempts` | Invocation → attempts |
| `waits` | Invocation → waits |
| `wait_request` | Wait → request artifact, if present |
| `bindings` | Invocation → input binding records |
| `selected_edge` | Binding → chosen edge definition |
| `selected_artifact` | Value binding → chosen artifact |
| `produces` | Invocation → accepted output artifacts |
| `causes` | Record → invocations named by recorded failure causes |
| `provenance` | Artifact → producer invocation when applicable and input artifacts |
| `reuses` | Extension → preserved scope, wrapper invocation and previous graph |

## Paging and bounds

Page size counts candidates **before** filtering. It defaults to one and must
be positive, at most the smaller of the store maximum and inspection ceiling
(default 4096). For ordinary pages pass `next` as `cursor` with identical
selectors and pin until `next` is absent. A run listing cursor carries the pin.
An empty page can still advance.

Changes use a store-wide exclusive offset. Save `next` as `after`, never the
integer `items[i].cursor`. Freeze `through` at the first page's `position`
to drain a finite range; stop when the returned offset equals the supplied
offset. Omit `through` to capture a new upper bound on each call. Each item's
position identifies its own commit. Workflow tokens are capped at 16 KiB
within codec limits.

## Content, authorization and failures

The host must enable `Runtime::with_inspection_policy` and return nonempty
`workflow_labels` for the operation, covering even errors and filtered results.
Every query rechecks discovery. Navigation, history and changes require
structure; exact content reads require content permission independently.
Denied candidates are omitted. Traversal checks both endpoints.

- `payload` selects the full header, definition, record or event; `artifact_value`
  selects a verified artifact value. Both return canonical CBOR bytes.
- `read_content(T)` requires `ReadArtifact` and `ArtifactValue`; it checks
  available data against the declared value type without conversion.
- `read_original_artifact()` requires `ReadOriginalArtifact` and `ArtifactValue`;
  it returns the verified stored bytes without re-encoding.

`max_bytes` bounds encoded content, including wrappers. It must be positive
and fit the configured inspection content ceiling (default 64 MiB) and codec
limits. Only `available` includes `data` and `protection`. `expired`,
`not_retained` and `too_large` omit both. Pins do not retain blobs.

Malformed dynamic selectors, bounds or tokens fail with `E_INPUT`. Missing
or denied exact targets and disabled inspection yield `E_POLICY`; corruption
yields `E_DIGEST`, response limit exhaustion `E_BUDGET`, and incompatible
typed output `E_OUTPUT_SCHEMA`. Operational storage errors propagate separately.
There is no authored retry. Before fenced acceptance a recovered invocation
can read again under current authority. After acceptance replay uses the
committed result, even if the target has since changed.
