import { test } from 'node:test';
import assert from 'node:assert/strict';
import { compare, verify } from './policy.mjs';

test('limits may tighten but cannot silently disappear or reverse direction', () => {
  const base = { max: { lines: 80 }, min: { patch: 95 }, crate: { max_uncovered_lines: 1 } };
  compare(base, { max: { lines: 79 }, min: { patch: 96 }, crate: { max_uncovered_lines: 0 } });
  for (const change of [{ min: {} }, { min: { patch: '99' } }, { min: { patch: 94 } },
    { max: { lines: 81 } }, { crate: { max_uncovered_lines: 2 } }]) {
    assert.throws(() => compare(base, { ...base, ...change }), /limit/);
  }
  assert.throws(() => verify('HEAD'), /SHA/);
});
