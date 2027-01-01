// Independent, deliberately small CBOR/JCS/hash checker for the fixed native fixture.
// This is not a replacement for the Rust verifier or a general CDDL implementation.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

const root = new URL('../', import.meta.url);
const lines = readFileSync(new URL('crates/htlk-runtime/tests/fixtures/native-empty.hex', root), 'utf8').trim().split(/\r?\n/);
const fingerprint = lines.shift().replace(/^fingerprint=/, '');
const scopeDigest = lines.shift().replace(/^root_scope=/, '');
const hex = lines.join('');
assert.match(hex, /^(?:[0-9a-f]{2})+$/);
const bytes = Buffer.from(hex, 'hex');
const sha = (...parts) => `sha256:${parts.reduce((hash, part) => hash.update(part), createHash('sha256')).digest('hex')}`;
const text = new TextDecoder('utf-8', { fatal: true });
function decode(bytes) {
  let offset = 0;
  function take(count) {
    assert(count <= bytes.length - offset, 'truncated CBOR');
    const value = bytes.subarray(offset, offset + count);
    offset += count;
    return value;
  }
  function item(depth = 0) {
    assert(depth <= 128, 'fixture nesting limit');
    const start = offset;
    const initial = take(1)[0], major = initial >> 5, info = initial & 31;
    let value;
    if (major === 7) {
      assert([20, 21, 22].includes(info), 'unsupported fixture simple value');
      value = info === 22 ? null : info === 21;
    } else {
      let argument = BigInt(info);
      if (info >= 24) {
        assert(info <= 27, 'indefinite/reserved CBOR');
        const width = 2 ** (info - 24);
        argument = 0n;
        for (const byte of take(width)) argument = (argument << 8n) | BigInt(byte);
        assert(argument >= [24n, 256n, 65536n, 4294967296n][info - 24], 'non-shortest CBOR argument');
      }
      if (major < 2) {
        assert(argument <= 9223372036854775807n, 'outside HTLK integer range');
        value = major === 0 ? argument : -1n - argument;
      } else {
        assert(argument <= BigInt(bytes.length), 'fixture length bound');
        const length = Number(argument);
        if (major === 2) value = take(length);
        else if (major === 3) value = text.decode(take(length));
        else if (major === 4) value = Array.from({ length }, () => item(depth + 1));
        else if (major === 5) {
          value = new Map(); let previous;
          for (let index = 0; index < length; index++) {
            const key = item(depth + 1);
            assert.equal(typeof key.value, 'string');
            if (previous) assert(Buffer.compare(previous, key.raw) < 0, 'map ordering/duplicate key');
            previous = key.raw;
            value.set(key.value, item(depth + 1));
          }
        } else assert.fail('tags are outside the fixture profile');
      }
    }
    return { value, raw: bytes.subarray(start, offset) };
  }
  const value = item(); assert.equal(offset, bytes.length, 'trailing CBOR'); return value;
}
const get = (node, key) => {
  assert(node.value instanceof Map); assert(node.value.has(key), `missing ${key}`); return node.value.get(key);
};
const envelope = decode(bytes);
assert.equal(envelope.value.size, 4);
assert.equal(get(envelope, 'format').value, 'htlk.executable.graph');
assert.equal(get(envelope, 'version').value, '0.1');
const payload = get(envelope, 'payload').value;
assert(Buffer.isBuffer(payload));
assert.equal(sha('htlk.executable.graph/0.1\n', payload), fingerprint);
assert.equal(get(envelope, 'fingerprint').value, fingerprint);
const document = decode(payload);
assert.equal(document.value.size, 10);
assert.equal(get(document, 'ir_version').value, '0.1');
assert.equal(get(document, 'graph_id').value, 'fixture.empty');
assert.equal(get(document, 'root_scope').value, scopeDigest);
const scopes = get(document, 'scopes'); assert.equal(scopes.value.size, 1);
const scope = get(scopes, scopeDigest);
assert.equal(sha('htlk.scope/0.1\n', scope.raw), scopeDigest);
assert.equal(scope.value.size, 8);
for (const key of ['inputs', 'outputs', 'carried', 'limits']) assert.equal(get(scope, key).value.size, 0);
for (const key of ['nodes', 'edges']) assert.equal(get(scope, key).value.length, 0);
for (const key of ['preconditions', 'postconditions']) assert.deepEqual(get(scope, key).value.map(node => node.value), ['literal', true]);
for (const key of ['bindings', 'libraries', 'templates', 'schema_uris']) assert.equal(get(document, key).value.size, 0);
const profile = get(document, 'profile');
assert.equal(get(profile, 'core_version').value, '0.1');
assert.equal(get(profile, 'mcp_protocol_version').value, '2025-11-25');
const documents = get(document, 'documents'); assert.equal(documents.value.size, 1);
const policyId = get(profile, 'policy_document').value;
const policyBytes = get(documents, policyId).value;
assert.equal(sha(policyBytes), policyId);
function jcs(value) {
  if (Array.isArray(value)) return `[${value.map(jcs).join(',')}]`;
  if (value !== null && typeof value === 'object') return `{${Object.keys(value).sort().map(key => `${JSON.stringify(key)}:${jcs(value[key])}`).join(',')}}`;
  if (typeof value === 'number') assert(Number.isFinite(value) && (!Number.isInteger(value) || Number.isSafeInteger(value)));
  return JSON.stringify(value);
}
assert.equal(jcs(JSON.parse(text.decode(policyBytes))), text.decode(policyBytes));
function implementation(domain, parts) {
  const hash = createHash('sha256').update(domain);
  for (const source of parts) {
    const length = Buffer.alloc(8); length.writeBigUInt64BE(BigInt(source.length));
    hash.update(length).update(source);
  }
  return `sha256:${hash.digest('hex')}`;
}
const sources = (crate, files) => files.map(file => readFileSync(new URL(`crates/${crate}/src/${file}`, root)));
const rawDigest = value => Buffer.from(value.slice(7), 'hex');
// Independent explicit coverage lists: do not infer these from Rust source text.
const model = implementation('htlk.model-implementation/0.1\n', [
  ...sources('htlk-executable', [
    'implementation.rs', 'lib.rs', 'document.rs', 'envelope.rs', 'digest.rs',
    'identifier.rs', 'json/mod.rs', 'json/pointer.rs', 'metadata.rs', 'mcp/mod.rs', 'mcp/policy.rs', 'mcp/result.rs', 'options.rs', 'policy.rs',
    'record_accounting.rs', 'uri_template.rs',
    'expression/mod.rs', 'expression/error.rs', 'expression/wire.rs', 'expression/template.rs',
    'graph/mod.rs', 'graph/inspection.rs', 'graph/error.rs', 'graph/wire.rs',
    'types/mod.rs', 'types/builtin.rs', 'types/error.rs', 'types/wire.rs',
    'cbor/mod.rs', 'cbor/accounting.rs', 'cbor/decode.rs', 'cbor/encode.rs',
    'cbor/error.rs', 'cbor/limits.rs', 'cbor/value.rs',
  ]),
  Buffer.from('cbor2=1.2.0;half=2.7.1;ryu-js=1.0.3;serde_json=1.0.157;url=2.5.9;sha2=0.11.1'),
]);
const analyzer = implementation('htlk.analyzer-implementation/0.1\n', [
  rawDigest(model),
  ...sources('htlk-analyzer', [
    'implementation.rs', 'lib.rs', 'analyzed.rs', 'error.rs', 'context.rs', 'diagnostic.rs', 'regex.rs', 'linkage/mod.rs', 'linked.rs',
    'linkage/binding.rs', 'graph/mod.rs', 'graph/bindings.rs', 'graph/waits.rs',
    'structure.rs', 'type_check/mod.rs',
    'type_check/compatibility.rs', 'type_check/unification.rs', 'type_check/projection.rs',
    'type_check/accounting.rs', 'type_check/resolution.rs',
    'type_check/inference.rs', 'type_check/calls.rs',
    'schema/mod.rs', 'schema/native.rs', 'schema/catalog.rs', 'schema/hints.rs', 'schema/locations.rs',
    'schema/resources.rs', 'schema/projection.rs',
    'schema/inference/mod.rs', 'schema/inference/merge.rs', 'schema/inference/wire.rs', 'mcp_protocol.rs',
    '../assets/mcp-2025-11-25.schema.json',
  ]),
  Buffer.from('jsonschema=0.62.0;regex=1.13.2;regex-automata=0.4.19;regex-syntax=0.8.12;iri-string=0.7.14;serde=1.0.230;serde_json=1.0.157'),
]);
const native = parts => implementation('htlk.native-implementation/0.1\n', parts);
assert.equal(get(profile, 'core_digest').value, native([
  rawDigest(model), rawDigest(analyzer),
  ...sources('htlk-runtime', [
    'lib.rs', 'native/mod.rs', 'evaluate/mod.rs', 'evaluate/binary.rs', 'evaluate/call.rs', 'evaluate/collection.rs', 'evaluate/projection.rs', 'evaluate/checked/mod.rs', 'evaluate/checked/callback.rs', 'runtime_type/mod.rs', 'runtime_type/builtin.rs', 'runtime_type/projection.rs',
    'runtime_type/schema.rs', 'native/registry.rs', 'stdlib/mod.rs', 'verified.rs', 'identity.rs', 'failure.rs', 'records/mod.rs', 'records/labels.rs', 'records/manifest.rs', 'store/mod.rs', 'store/schema.rs', 'store/ownership.rs', 'store/tests.rs', 'store/worker/mod.rs',
    'store/data/mod.rs', 'store/data/routing.rs', 'store/data/reporting.rs', 'store/data/sqlite.sql', 'store/data/postgres.sql', 'store/local.rs',
    'store/db.rs', 'store/postgres/mod.rs', 'store/postgres/checkpoints.rs', 'store/postgres/recovery.rs', 'store/postgres/schema.rs', 'store/postgres/values.rs', 'store/postgres/sql.rs', 'store/postgres/tests.rs', 'store/postgres/client.rs', 'store_postgres.sql',
    'store/transitions/mod.rs', 'store/transitions/batch.rs', 'store/transitions/response.rs', 'store/transitions/delivery.rs',  'store/replay/mod.rs', 'store/replay/initialization.rs', 'store/replay/records.rs', 'store/replay/ownership.rs', 'store/replay/terminal.rs',
    'store/inspection/mod.rs', 'store/inspection/pages.rs', 'store/inspection/projection.rs', 'store/inspection/publication.rs', 'store/inspection/schema.sql', 'store/inspection/keys.sql', 'store/inspection/catalog.sql', 'store/inspection/split_keys.sql', 'store/ranges.rs', 'store/inspection/legacy.sql', 'store/inspection/ordinals.sql', 'store/inspection/ranges.sql', 'store/inspection/location.sql', 'store/partitions.rs', 'inspection/mod.rs', 'inspection/pages.rs', 'inspection/content.rs', 'inspection/history.rs', 'inspection/navigation/mod.rs', 'inspection/navigation/selection.rs', 'inspection/navigation/relations.rs', 'inspection/navigation/authored.rs', 'inspection/navigation/recorded.rs', 'inspection/tokens.rs',
    'inspection/workflow/mod.rs', 'inspection/workflow/input.rs', 'inspection/workflow/output.rs',
    'store.sql', 'runtime.rs', 'store/registration.rs', 'store_registration.sql', 'artifact/mod.rs', 'store/artifacts/mod.rs', 'store/artifacts/publication.rs', 'store/artifacts/ordered.rs', 'store/artifacts/recovery.rs', 'store/artifacts/tests.rs', 'store_artifacts.sql', 'clock.rs', 'run/mod.rs', 'run/inputs.rs', 'run/initial.rs', 'store/runs/mod.rs', 'store/runs/publication.rs', 'store_runs.sql', 'binding/mod.rs', 'binding/admission.rs', 'influence.rs', 'store/execution/mod.rs', 'store/execution/checkpoints.rs', 'store/execution/deadlines.rs', 'store/execution/receipts.rs',  'execution/mod.rs', 'execution/discovery.rs', 'execution/coordinator.rs', 'execution/model.rs', 'execution/checkpoint.rs', 'execution/frame.rs', 'execution/step/mod.rs', 'execution/step/operation.rs', 'execution/step/accept.rs', 'execution/step/close.rs', 'execution/step/admission.rs', 'execution/step/diagnostics.rs', 'execution/step/schedule.rs', 'execution/step/batch.rs', 'execution/step/selection.rs', 'execution/working.rs', 'execution/composite/mod.rs', 'execution/composite/child.rs', 'execution/composite/iteration.rs', 'execution/control/mod.rs', 'execution/control/stop.rs', 'execution/waits.rs', 'execution/host/mod.rs', 'execution/host/wake.rs', 'execution/host/approval.rs', 'execution/host/reply.rs', 'execution/host/cancel.rs', 'execution/inspection/mod.rs', 'execution/inspection/run.rs', 'execution/inspection/node.rs', 'execution/inspection/attempts.rs', 'execution/inspection/waits.rs', 'execution/inspection/history.rs', 'execution/mcp/evidence/mod.rs', 'execution/mcp/evidence/inspect.rs', 'execution/mcp/evidence/record.rs', 'execution/mcp/samples.rs',
    'mcp/mod.rs', 'mcp/client/mod.rs', 'mcp/client/auth/mod.rs', 'mcp/client/auth/challenge.rs', 'mcp/client/auth/discovery.rs', 'mcp/client/auth/exchange.rs', 'mcp/client/protocol/mod.rs', 'mcp/client/protocol/sampling.rs', 'mcp/client/notifications.rs', 'mcp/client/services/mod.rs', 'mcp/client/services/catalog.rs', 'mcp/client/tasks/mod.rs', 'mcp/client/tasks/dispatch.rs', 'mcp/client/tasks/result.rs', 'mcp/client/tasks/wait.rs', 'mcp/client/tasks/time.rs', 'mcp/client/tasks/inventory.rs', 'mcp/client/tasks/negotiation.rs', 'mcp/client/receiver/mod.rs', 'mcp/client/receiver/control.rs', 'mcp/client/receiver/list.rs', 'mcp/client/subscriptions.rs', 'mcp/client/interactions/mod.rs', 'mcp/client/interactions/admission.rs', 'mcp/client/interactions/completion.rs', 'mcp/client/interactions/urls.rs', 'mcp/client/interactions/url.rs', 'mcp/client/workers.rs', 'mcp/client/work.rs',
    'mcp/client/session/mod.rs', 'mcp/client/session/lifecycle.rs', 'mcp/client/session/wire/startup.rs', 'mcp/client/session/wire/mod.rs', 'mcp/client/session/wire/routing/mod.rs', 'mcp/client/session/wire/routing/events.rs', 'mcp/client/session/wire/routing/replies.rs', 'mcp/client/session/wire/routing/registration.rs', 'mcp/client/session/wire/admission.rs', 'mcp/client/session/wire/exchange.rs', 'mcp/client/session/wire/callbacks/mod.rs', 'mcp/client/session/wire/callbacks/attribution.rs', 'mcp/client/session/wire/callbacks/execution.rs', 'mcp/client/session/wire/callbacks/delivery.rs',
    'mcp/client/session/wire/tasks/mod.rs', 'mcp/client/session/wire/tasks/control.rs', 'mcp/client/session/wire/tasks/acceptance.rs', 'mcp/client/session/wire/notifications/mod.rs', 'mcp/client/session/wire/notifications/progress.rs', 'mcp/client/session/wire/notifications/control.rs', 'mcp/client/session/wire/notifications/subscription.rs',
    'mcp/client/session/wire/http/mod.rs', 'mcp/client/session/wire/http/receive.rs', 'mcp/client/session/wire/payload.rs', 'mcp/client/session/wire/sse.rs',
    'mcp/native_sessions.rs', 'mcp/control.rs', 'execution/mcp/mod.rs', 'execution/mcp/prepare.rs', 'execution/mcp/dispatch.rs', 'execution/mcp/recorded.rs', 'execution/mcp/normalize.rs', 'execution/mcp/capacity.rs', 'execution/mcp/outcome.rs', 'execution/mcp/failure.rs', 'execution/mcp/recovery.rs', 'execution/approval.rs', 'execution/extension/mod.rs', 'execution/extension/shape.rs', 'execution/extension/selection.rs', 'execution/extension/inputs.rs', 'execution/extension/mount.rs', 'execution/extension/transaction.rs', 'store_late.sql', 'retention.rs', 'source/mod.rs', 'source/attachments.rs', 'source/encode.rs', 'source/decode.rs', 'store/retention/mod.rs', 'store/retention/protection.rs', 'store/retention/expiry.rs', 'store/retention/collection.rs', 'execution/recovery/mod.rs', 'execution/recovery/origins.rs', 'execution/recovery/artifacts.rs', 'execution/recovery/attempts.rs', 'execution/recovery/waits.rs', 'mcp/protocol.rs', 'mcp/extract/mod.rs', 'mcp/extract/scan.rs', 'mcp/extract/parse.rs', 'mcp/extract/selection.rs', 'mcp/normalize.rs', 'uri_template.rs',
    'artifact/access.rs', 'execution/artifacts.rs', 'execution/boundary.rs', 'execution/retry.rs',
    'execution/processing.rs',
    'store/mcp/mod.rs', 'store/mcp/work/mod.rs', 'store/mcp/work/claims.rs', 'store/mcp/work/delivery.rs', 'store/mcp/work/settlement.rs', 'store/mcp/leases.rs', 'store/mcp/history.rs', 'store/mcp/ingress.rs', 'store/mcp/decode.rs', 'store/mcp/journal.rs', 'store/mcp/replies/mod.rs', 'store/mcp/replies/late.rs', 'store/mcp/run/mod.rs', 'store/mcp/run/admission.rs', 'store/mcp/run/accounting.rs', 'store/mcp/run/recovery.rs', 'store/mcp/schema.sql',
    'store/mcp/tasks/mod.rs', 'store/mcp/tasks/admission.rs', 'store/mcp/tasks/control.rs', 'store/mcp/tasks/cancellation.rs', 'store/mcp/tasks/lifecycle.rs', 'store/mcp/tasks/records.rs', 'store/mcp/tasks/schema.sql', 'store/mcp/remote/mod.rs', 'store/mcp/remote/intent.rs', 'store/mcp/remote/outcomes.rs', 'store/mcp/remote/errors.rs', 'store/mcp/remote/records.rs', 'store/mcp/remote/schema.sql',
    'store/mcp/subscriptions/mod.rs', 'store/mcp/subscriptions/records.rs', 'store/mcp/subscriptions/intent.rs', 'store/mcp/subscriptions/settlement.rs', 'store/mcp/subscriptions/schema.sql',
    'store/mcp/url/mod.rs', 'store/mcp/url/state/mod.rs', 'store/mcp/url/state/inspection.rs', 'store/mcp/url/state/errors.rs', 'store/mcp/url/state/registration.rs', 'store/mcp/url/state/consent.rs', 'store/mcp/url/schema.sql',
  ]),
  Buffer.from('rusqlite=0.43.0;features=bundled,cache,fallible_uint,functions'),
  Buffer.from('postgres=0.19.14;tokio-postgres=0.7.18;postgres-native-tls=0.5.3;native-tls=0.2.18'),
]));
assert.equal(get(get(profile, 'regex_engine'), 'implementation_digest').value,
  native([...sources('htlk-runtime', ['native/mod.rs', 'evaluate/mod.rs', 'evaluate/binary.rs',
    'evaluate/call.rs', 'evaluate/collection.rs', 'evaluate/projection.rs']), rawDigest(analyzer)]));
assert.equal(get(get(profile, 'uri_template_engine'), 'implementation_digest').value,
  native([...sources('htlk-runtime', ['native/mod.rs', 'uri_template.rs']), rawDigest(model)]));
assert.equal(get(get(profile, 'schema_validator'), 'implementation_digest').value, analyzer);
// Runtime identity goldens use an independent encoder, not the Rust helpers.
// This corpus needs only small arrays, nonnegative small counters and short text.
const runtimeVectors = JSON.parse(readFileSync(new URL('crates/htlk-runtime/tests/fixtures/runtime-identities.json', root), 'utf8'));
function identityCbor(value) {
  if (Array.isArray(value)) {
    assert(value.length < 24);
    return Buffer.concat([Buffer.from([0x80 | value.length]), ...value.map(identityCbor)]);
  }
  if (typeof value === 'number') {
    assert(Number.isInteger(value) && value >= 0 && value < 24);
    return Buffer.from([value]);
  }
  assert.equal(typeof value, 'string');
  const bytes = Buffer.from(value, 'utf8');
  assert(bytes.length < 256);
  return Buffer.concat([Buffer.from(bytes.length < 24 ? [0x60 | bytes.length] : [0x78, bytes.length]), bytes]);
}
const runtimeHash = (domain, ...args) => sha(identityCbor([`htlk.${domain}`, '0.1', ...args]));
const runtimeRoot = runtimeHash('root_scope', 'example-run');
const invocation = runtimeHash('invocation', runtimeRoot, 'work');
const content = runtimeHash('value', 'string', 'hello');
assert.deepEqual(runtimeVectors, {
  root: runtimeRoot, invocation,
  child: runtimeHash('child_scope', invocation),
  iteration: runtimeHash('iteration', invocation, 0),
  attempt: runtimeHash('attempt', invocation, 1),
  input_wait: runtimeHash('wait', invocation, 'input', 0),
  approval: runtimeHash('wait', invocation, 'approval', 0),
  approval_1: runtimeHash('wait', invocation, 'approval', 1),
  extended: runtimeHash('extended_root', 'example-run', 1),
  effect: runtimeHash('effect', invocation), content,
  artifact: runtimeHash('artifact', invocation, 'value', content),
  run_input: runtimeHash('run_input', 'example-run', 0, 'seed', content),
});
console.log(JSON.stringify({ fixture: 'native-empty', bytes: bytes.length, payload_bytes: payload.length, fingerprint, scope: scopeDigest, independent_cbor_jcs_hash_checks: true }, null, 2));
