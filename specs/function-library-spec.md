# Function libraries

A function library is a set of pure, typed functions identified by a library ID,
version and exact implementation digest. A predicate returns `boolean`; an
accessor selects data, a transformation constructs a value, a conversion changes
representation and an aggregation reduces a collection. These classes describe
intent. Only signatures determine where a call type checks. In particular,
`append(list(T), T) -> list(T)` cannot itself be a condition.

## Standard catalog

The [standard predicate reference](predicate-library-reference.md) defines
the result and failure conditions for each predicate in this catalog.

Each category has ID `htlk.` followed by the suffix below. The source alias is
the suffix except where indicated. A category is available only through its
complete linked manifest. That manifest lists the exact signatures, including
type variables, optional ports and static callback parameters. A function name
has one signature; integer and float variants use distinct names. Core operators,
`length`, `present`, `status`, `error` and `render` need no library.

| Suffix | Alias if different | Contract |
|---|---|---|
| `logic` | | Boolean counts and thresholds; all and none hold for empty lists |
| `compare` | | Same-representation ordering and structural equality |
| `presence` | | Absence, explicit null and empty values are distinct |
| `type` | `types` | Inspect the available representation, never infer erased aliases |
| `math` | | Checked arithmetic; reject overflow, nonfinite results and zero divisors |
| `text` | | Scalar indices, UTF-8 byte lengths only when explicit |
| `regex` | | Pinned engine, non-overlapping matches, capture zero is the whole match |
| `list` | | Zero-based indices, half-open slices, stable filtering and distinct values |
| `set` | | Distinct list members in first encounter order, left operand first |
| `map` | | Exact key matching, UTF-8 key order, right operand wins on merge |
| `json` | | Strict duplicate-aware parsing, RFC 6901 pointers |
| `schema` | | Only admitted schemas; no external resolution |
| `time` | | Explicit reference instants, UTC normalization, no system clock |
| `duration` | | Checked fixed milliseconds, 24-hour days |
| `uri` | | Lexical component parsing and resolution |
| `net` | | Address and network calculations without DNS |
| `path` | | Lexical slash-separated paths without filesystem access |
| `format` | | Syntax checks with pinned standards data |
| `convert` | | Explicit checked conversions; optional variants distinguish invalid input |
| `encoding` | | Strict codecs; no implicit character replacement |
| `bytes` | | Exact binary values, byte offsets |
| `digest` | | Explicit algorithm and input representation |
| `version` | | Semantic Versioning 2.0.0 precedence |
| `stats` | | Empty sum is zero, empty product one, undefined aggregates absent |
| `execution` | | Supplied terminal outcomes only; no scheduling |
| `error` | `errors` | Error observations confer no retry authority |
| `mcp-content` | `content` | Original blocks and pinned selection, see [MCP](mcp-spec.md) |
| `mcp-validation` | `validation` | Keep declared and recovered assessments distinct |
| `template` | | Template inspection without recursive expansion |

## Admission and evaluation

An empty registry links no categories. A host can select individual categories,
a set or the complete catalog. A batch must verify signatures, exact coverage,
identities and total limits before committing any changes. Only a known standard
registration may satisfy a repeated standard selection. Matching metadata alone
cannot establish implementation provenance.

Bundle version `1` binds the ordered mapping from aliases to IDs, versions and
implementation digests. Source resolution checks the whole selection; only
libraries reached through calls or static callbacks enter the executable.
Compiler and runtime independently check the manifests. A bundle is not a
dispatch target. No source or executable may install implementations.

The bundle digest is SHA-256 of `htlk.standard/1` followed by LF and the
category records in ascending alias byte order. Each record contains the
alias, ID and version (each UTF-8 preceded by its unsigned 64-bit big-endian
byte count), then the raw 32-byte implementation digest. An absent or ambiguous
category disables the bundle. Unrelated custom IDs do not enter the hash.

For new native categories the implementation digest is SHA-256 of
`htlk.function-library/1` followed by LF, then the UTF-8 ID, category module
bytes, shared `stdlib/support.rs` bytes and raw executable implementation
digest. Prefix each contribution with its unsigned 64-bit big-endian length.
The pre-existing `htlk.mcp-content` version 1 retains its own source framing.

Functions must charge work before scanning, copying, allocating or invoking
callbacks. Results cannot mutate arguments. A missing optional selection yields
absence; a present null is a value. Invalid required operands fail. Optional
conversion may absorb an invalid representation, never unavailable input,
allocation failure or `E_EXPRESSION_LIMIT`. Short-circuit branches and lazy
fallbacks must not read unselected sources. Ordinary calls evaluate arguments
before dispatch; lazy operands require evaluator support.

For trusted standard calls only, `default_if_absent`, `default_if_null`,
`default_if_empty`, and `coalesce` skip the second operand when the first
value respectively is present, is non-null, is nonempty, or is present and
non-null. `get_or_default` skips its third operand on an exact key hit.
`implies` skips the consequent of a false premise. Both branches must type
check. The evaluator supplies the selected value in the unused slot so ordinary
checked dispatch and actual-result checks still apply. A custom registration
does not acquire these semantics by using the same name.

The standard catalog selects `htlk.mcp-content` version 2; all other categories
select version 1. Content v2 appends the raw v1 digest to its implementation
preimage. MCP validation appends the bytes of `stdlib/schema.rs` because it
also invokes the admitted-schema helper. Schema arguments are exact retrieval
URIs already available to the host's admitted validator; no dynamic loading.
