# Standard function library

Use the [signature tables](function-signatures.md) to find functions by category.
The [standard predicate reference](../specs/predicate-library-reference.md)
shows when each predicate returns true, returns false or fails.
A predicate returns a Boolean. `list.append` instead returns a new list, so put
it inside `eval` to keep that list or inside a Boolean expression to test it.
Core `length`, `present`, `render`, `status`, `error` and operators need no link.

## Link libraries in Rust

Start with your [host configuration](runtime-guide.md#configure-the-host).
With a mutable `NativeRegistry` named `registry` and `CompilerConfig` named
`config`, link all 29 categories and give the compiler the same manifests:

```rust,ignore
let libraries = registry.link_all_standard_libraries()?;
config.libraries.extend(libraries.by_digest());
let compiler = htlk_compiler::Compiler::new(config)?;
assert_eq!(compiler.standard_bundle_digest(), libraries.bundle_digest());
```

For a smaller host, select individual categories:

```rust,ignore
use htlk_runtime::StandardLibrary::{List, Text};
let libraries = registry.link_standard_libraries([List, Text])?;
config.libraries.extend(libraries.by_digest());
```

`link_standard_library(List)` returns one `Library`. Registration is atomic;
repeating a standard selection is safe. `NativeRegistry::new` starts empty.
An existing custom registration cannot satisfy a trusted standard selection.
Keep using `register` for custom functions. For compiler-only discovery use
`StandardLibraryCatalog::discover(StandardLibrarySelection::All, &limits)`.

## Generate the source pins

From the same build as the host, run:

```console
cargo run -p htlk-runtime --locked --example standard_library -- list
cargo run -p htlk-runtime --locked --example standard_library -- declare --all
cargo run -p htlk-runtime --locked --example standard_library -- declare htlk.list
cargo run -p htlk-runtime --locked --example standard_library -- describe htlk.list.append
cargo run -p htlk-runtime --locked --example standard_library -- manifest --all
```

In each module that uses the library, paste the printed declaration after
`ir_version` and any `import` statements.
Use `declare --all` for `std.list.append` and `std.text.is_blank`. For selective
linking use one `declare ID` per category, then call `list.append` and
`text.is_blank` directly. `manifest ID` prints the exact JSON manifest.
The bundle requires one unambiguous pin per category. A new implementation can
change the bundle digest; regenerate source pins and rebuild affected modules.
Only libraries reached through calls or static callback references enter the executable.

## Accumulate results

This node fragment assumes the `std` declaration. The original list stays
available to the postcondition.

```htlk
step = eval(list(string), std.list.append(inputs.items, inputs.item)) {
    inputs = { items = list(string), item = string }
    preconditions = std.text.is_not_blank(inputs.item)
    postconditions = length(outputs.value) == std.math.increment(length(inputs.items))
}
```

Inside a loop, bind `carried.items` to `step.inputs.items`, the new value to
`step.inputs.item`, and `step.outputs.value` to both `next.items` and the loop
output. `until = length(next.items) >= 3` checks the proposed list.
The [workflow tests](../tests/standard_library.rs) show complete source, a
static callback such as `&std.math.is_even`, and equivalent direct/bundle pins.

## Behavior by category

| Namespace under `std` | Rules and examples |
|---|---|
| `logic` | `majority` requires more than half. `all` and `none` hold for an empty list. `implies` skips the consequent when its premise is false. |
| `compare` | Structural equality preserves integer/float representation. `between` includes both endpoints. `within_percent` uses the second argument as reference. |
| `presence` | `default_if_absent` keeps present null. `coalesce` replaces absence and null. `default_if_empty` recognizes empty text, bytes, lists and maps. Unused fallbacks are skipped. |
| `types` | `type_of` describes the stored representation. Records and regexes use maps; `is_record` and `is_regex` consult the admitted parameter type. |
| `math` | Use separate integer and float signatures. Overflow, nonfinite results and zero divisors fail. `modulo` is Euclidean. `round` rounds ties away from zero. |
| `convert` | Numeric and Boolean parsers take strings. `try_` parsers produce absence for invalid representations. Radices are 2 through 36. |
| `text` | Offsets count Unicode scalars. Slices exclude the end. Padding takes a single scalar. Normalization accepts NFC, NFD, NFKC and NFKD. |
| `regex` | `matches` covers the entire input; `search` finds a substring. Capture zero is the whole match. Unique capture rejects multiple matches. Replacement text is literal. |
| `list` | `get` returns absence past the end. Negative indices fail. `range` excludes its end; `zip` stops at the shorter list. Sorting accepts homogeneous strings, integers or floats. |
| `set` | Distinct members retain first encounter order, left before right. Two empty sets have similarity 1. |
| `map` | Homogeneous maps use UTF-8 key order. Merge prefers the right side. `changed_keys` compares shared keys; additions and removals are separate. |
| `json` | Strict duplicate-aware parsing, canonical serialization, RFC 6901 pointers, merge patch and JSON Patch. `diff` returns an empty patch or a root replacement. `checked` validates without coercion. |
| `schema` | Pass an admitted retrieval URI. Validation errors identify instance and schema pointers. Field helpers inspect direct `required` and `properties` at the root; use `is_valid` for full schema semantics. |
| `content` | Version 2 adds direct block, media and data access to all [version 1 functions](mcp-guide.md#consume-result-content). Missing data is absence. |
| `validation` | Inspect separate MCP schema assessments. Missing and invalid assessments count as errors. A selected candidate with both structured and text origins counts as structured. |
| `execution` | Pass terminal outcomes, e.g. `std.execution.failed(status(@worker))`. Quorum counts supplied successes and does not schedule nodes. |
| `errors` | Pass `error(@worker)` or null. Classification never grants retry permission. |
| `time` | Use RFC 3339 instants, normalized to UTC, and calendar dates `YYYY-MM-DD`. Supply reference times explicitly. Milliseconds are signed Unix offsets. |
| `duration` | Signed integer followed by `ms`, `s`, `m`, `h` or `d`. Days are exactly 24 hours. `remaining` clamps at zero. |
| `format` | Syntax and code-table checks only. `is_country_code` uses uppercase alpha-2. `is_sha256` checks bare hex; `is_htlk_digest` includes the prefix. |
| `uri` | Relative references resolve against an explicit base. `query_param` returns the first matching decoded value. `same_origin` accounts for default HTTP(S) ports. |
| `net` | IPv4/IPv6 and CIDR operations require no DNS. Ports span 1–65535. Hostnames use ASCII labels. |
| `path` | Lexical slash-separated paths. `*` and `?` stay in one component, `**` crosses separators. No symlinks are resolved. |
| `bytes` | Exact binary equality, zero-based indexing and half-open slices. `from_list` accepts integers 0 through 255. |
| `encoding` | Standard padded Base64 or unpadded Base64URL. UTF-8 and percent decoding are strict. JSON escaping omits the surrounding quotes. |
| `digest` | Lowercase hex prefixed by `sha256:` or `sha512:`. Text uses UTF-8 and JSON uses canonical bytes. |
| `version` | SemVer precedence ignores build metadata. `satisfies` accepts Rust `semver` requirements. |
| `stats` | Population variance, linearly interpolated percentiles from 0 through 100, and encounter-ordered modes. Undefined aggregates return absence. |
| `template` | `std.template.placeholders(&greeting)` returns distinct sorted names. Doubled braces escape literal braces. Argument coverage checks names; `render` enforces parameter types. |

See the [contract](../specs/function-library-spec.md) for metering and identity.
