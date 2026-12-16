import { test } from 'node:test';
import assert from 'node:assert/strict';
import { score } from './mutation.mjs';

test('only viable mutants count and partial campaigns cannot pass', () => {
  const result = { caught: 4, missed: 1, unviable: 2, timeout: 0, total_mutants: 7 };
  assert.equal(score(7, result), 80);
  assert.equal(score(7, { ...result, caught: 3, missed: 2 }), 60);
  assert.throws(() => score(8, result));
  assert.throws(() => score(7, { ...result, timeout: 1 }));
  assert.throws(() => score(7, { ...result, missed: -1 }));
});
