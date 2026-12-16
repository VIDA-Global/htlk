import { test } from 'node:test';
import assert from 'node:assert/strict';
import { findings } from './security.mjs';

test('CodeQL severity resolves extension rules and rejects missing evidence', () => {
  const rule = { id: 'rust/test', properties: { 'security-severity': '7.0' } };
  const run = { tool: { driver: {}, extensions: [{ rules: [rule] }] }, results: [{ ruleId: rule.id }] };
  assert.equal(findings({ runs: [run] }).length, 1);
  rule.properties['security-severity'] = '6.9';
  assert.deepEqual(findings({ runs: [run] }), []);
  assert.throws(() => findings({ runs: [] }));
  assert.throws(() => findings({ runs: [{ ...run, results: undefined }] }));
});
