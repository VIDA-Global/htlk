import assert from 'node:assert/strict';
import { test } from 'node:test';
import { patch } from './patch.mjs';

test('only executable additions across hunks count, including single-line replacements', () => {
  const diff = '+++ b/src/lib.rs\n@@ -1,2 +1,0 @@\n@@ -4 +2 @@\n@@ -10,0 +9,3 @@';
  const record = 'SF:src/lib.rs\nDA:1,0\nDA:2,1\nDA:10,0\nend_of_record';
  assert.deepEqual(patch(diff, record), { total: 2, missed: ['src/lib.rs:10'] });
  for (const input of ['', record.replace('lib', 'other'), record.replace('2,1', '2,x'), record.slice(0, -1)]) {
    assert.throws(() => patch(diff, input), /LCOV/);
  }
});
