import assert from 'node:assert/strict';
import { test } from 'node:test';
import { patch } from './patch.mjs';

test('path imports combine executions without double counting or hiding unmapped evidence', () => {
  const diff = '+++ b/src/x.rs\n@@ -0,0 +1,4 @@';
  const direct = 'SF:src/x.rs\nDA:1,1\nDA:2,0\nDA:3,0\nend_of_record';
  const imported = 'SF:tests/../src/x.rs\nDA:1,0\nDA:2,1\nDA:4,0\nend_of_record';
  const expected = { total: 4, missed: ['src/x.rs:3', 'src/x.rs:4'] };
  assert.deepEqual(patch(diff, `${direct}\n${imported}`), expected);
  assert.deepEqual(patch(diff, `${imported}\n${direct}`), expected);
  assert.throws(() => patch(diff, `${direct}\n${direct}`), /LCOV/);
  assert.throws(() => patch(diff, `${direct}\n${imported.replace('DA:4', 'DA:2')}`), /LCOV/);
});

test('only executable additions across hunks count, including single-line replacements', () => {
  const diff = '+++ b/src/lib.rs\n@@ -1,2 +1,0 @@\n@@ -4 +2 @@\n@@ -10,0 +9,3 @@';
  const record = 'SF:src/lib.rs\nDA:1,0\nDA:2,1\nDA:10,0\nend_of_record';
  assert.deepEqual(patch(diff, record), { total: 2, missed: ['src/lib.rs:10'] });
  for (const input of ['', record.replace('lib', 'other'), record.replace('2,1', '2,x'), record.slice(0, -1)]) {
    assert.throws(() => patch(diff, input), /LCOV/);
  }
});
