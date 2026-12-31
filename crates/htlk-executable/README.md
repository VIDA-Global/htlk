# HTLK Executable

The shared canonical executable model for HTLK. This crate owns bounded
construction, normalization, representation invariants, canonical CBOR/JSON,
content digests and executable envelopes.

Semantic analysis lives in **htlk-analyzer**. Host policy/implementation admission,
native registries, evaluation and actual-value enforcement live in **htlk-runtime**.
The model depends on neither crate.

## Construction and validation boundaries

- `Identifier`, `ValueType`, `Port`, `Expression` and `PromptTemplate` provide
  immutable normalized declarations with read-only views.
- `BuiltinType` is the closed set of language-defined scalar and structured
  built-in types, used through `ValueType::builtin` and `ValueTypeKind::Builtin`.
  `McpResourceResult` holds returned resource contents plus provenance/request
  information; `McpPromptResult` holds returned prompt messages and metadata.
  `McpToolResult` uniformly holds original tool protocol content, extracted JSON
  candidates, optional selected data, and independent validation assessments.
  These names are also their exact canonical wire spellings.
- `Scope`, `Node`, `Edge`, `PortTable` and `Operation` preserve canonical graph
  records, including closed shapes, positive bounds, unique IDs and array order.
- `ExecutionProfile`, `Library`, `FunctionSignature`, `ServerIdentity` and
  `McpBinding` describe pinned declarations rather than loading implementations.
- Tool bindings preserve optional actual output schemas and complete frozen
  `ToolResultPolicy` records. `ExtractionPolicy` and inferred/application adoption
  references have bounded closed codecs; missing canonical defaults are rejected.
- `CanonicalDocument` checks complete bounded representation, asserted record
  identities and retrieval-URI spelling. It does not resolve references, infer
  types, enforce use roles or compute a structural summary.
- `JsonDocument` implements bounded canonical external JSON; `PolicyDocument`
  validates the policy record's shape and numeric bounds without authorizing it.
- `ExecutableEnvelope` checks format/version, opaque payload and fingerprint.
  Its nested payload must separately pass canonical document decoding.

Consequently, a representable document with an unknown root, undeclared endpoint
or invalid contextual reference can reach the analyzer and receive a semantic
diagnostic. Expression and graph-model construction/codecs take limits, not use-site
contexts. `Scope` is a reusable definition: its ordinary or loop-body role comes
from each use, never a serialized label. The analyzer checks every actual scope
and expression use context, endpoint membership, binding coverage, and dependency
validity. Node and scope digests identify complete canonical records independently
of use-site role. Type APIs retain their distinct `TypeContext` requirements.

## Canonical CBOR

The public `cbor` module replaces the standalone codec package. Its adapter uses
pinned **cbor2 1.2.0** header/scalar primitives while retaining HTLK's restricted
deterministic profile, resource accounting, fallible allocation and strict ingress.
It rejects nonminimal encodings, negative zero, nonfinite floats, duplicate or
out-of-order keys, nontext keys, tags, indefinite lengths and trailing data.

```rust
use htlk_executable::cbor::{self, FiniteFloat, Limits, Map, Value};

let value = Value::Map(Map::try_from_entries([
    ("answer".into(), Value::Integer(42)),
    ("confidence".into(), Value::Float(FiniteFloat::new(1.0)?)),
])?);
let limits = Limits::default();
let bytes = cbor::encode(&value, &limits)?;
assert_eq!(cbor::decode(&bytes, &limits)?, value);
# Ok::<(), cbor::Error>(())
```

Integers and floats remain distinct, including integral floats. Unicode spelling
is preserved exactly. Limits bound complete encoded bytes and nesting depth,
including all headers and map keys. The default byte ceiling is 256 MiB; the
default depth is 64 and implementation ceiling 128;
controlled-stack tests cover construction, encoding, decoding and cleanup.

CBOR errors provide human-facing Display prose, including canonicality reasons
and configured resource maxima. Use `kind()` and zero-based `offset()` for
structured handling rather than parsing messages. Equality compares category and
offset; private diagnostic details do not affect it. Display and Debug omit input
contents, and applications control logging formats.

## Explicit canonical conversion

Public model types do not implement `serde::Serialize`. Use bounded `to_value`
wire views, `encode`/`decode`, and `JsonDocument` at canonical boundaries, with
explicit limits and contexts where required. Byte strings remain bytes,
expressions keep their canonical tagged arrays, and maps retain canonical order.
Internal JSON string processing still uses `serde_json`; Serde remains a backend
implementation detail rather than a public model capability.

```rust
use htlk_executable::{Expression, ScalarLiteral, JsonDocument, cbor::Limits};

let expression = Expression::literal(ScalarLiteral::Integer(42));
let value = expression.to_value(&Limits::default())?;
let json = JsonDocument::from_value(&value, &Limits::default())?;
assert_eq!(json.as_bytes(), br#"["literal",42]"#);
let bytes = expression.encode(&Limits::default())?;
assert_eq!(Expression::decode(&bytes, &Limits::default())?, expression);
# Ok::<(), Box<dyn std::error::Error>>(())
```

Expression construction normalizes representable syntax. Canonical ingress checks
representation without repairing it. These APIs take limits, not an expression
context: they do not resolve names, infer types, evaluate expressions, or establish
contextual legality. The analyzer receives `ExpressionContext` at actual use sites
to check permissions, names, types, and callback placement.

`ExpressionError` includes representation/conversion failures and selected semantic
failures from analyzer checks (forbidden references and template declaration/slot
coverage). Its prose explains schema and canonicality rules without submitted data;
wrapped errors preserve source chains and codec offsets. Limits can fail directly,
through wrapped codec errors, or through a template parameter's `TypeError`.

## Digests and envelopes

`digest::hash_bytes` hashes exact bytes; `hash_cbor` hashes bounded canonical CBOR.
`record_digest` uses the closed record-domain prefixes. A `Digest` is a typed
32-byte identity with strict lowercase `sha256:` text. These are representation
and hashing APIs, not authorization or proof of matching external content.

```rust
use htlk_executable::{ExecutableEnvelope, cbor::Limits};

let limits = Limits::default();
let envelope = ExecutableEnvelope::new(vec![0xa0], &limits)?;
let encoded = envelope.encode(&limits)?;
assert_eq!(ExecutableEnvelope::decode(&encoded, &limits)?, envelope);
# Ok::<(), htlk_executable::EnvelopeError>(())
```

The repository's `docs/executable-api.md` contains the detailed cross-crate API
reference, including canonical field shapes, domains, resource accounting,
schema semantics and runtime contracts. Its Rust examples are doctested by the facade.

Licensed under the Apache License, Version 2.0.
