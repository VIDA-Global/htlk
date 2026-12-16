import { test } from 'node:test';
import assert from 'node:assert/strict';
import { aggregate, score, shards } from './mutation.mjs';

function result(caught, missed, unviable = []) {
  const outcomes = [{ scenario: 'Baseline', summary: 'Success' }];
  for (const [summary, names] of Object.entries({ CaughtMutant: caught, MissedMutant: missed, Unviable: unviable })) {
    for (const name of names) outcomes.push({ scenario: { Mutant: { name } }, summary });
  }
  return { outcomes, caught: caught.length, missed: missed.length, unviable: unviable.length,
    timeout: 0, total_mutants: outcomes.length - 1 };
}

test('aggregate score weights viable candidates rather than equally weighting shards', () => {
  const names = Array.from({ length: 20 }, (_, i) => `candidate-${i}`);
  const results = [result(names.slice(0, 17), []), result([], names.slice(17)), result([], [], ['unbuildable'])];
  assert.equal(aggregate([...names, 'unbuildable'], results).percent, 85);
  assert.equal(aggregate([], []).percent, null);
  assert.equal(aggregate(['a'], [result([], [], ['a'])]).percent, null);
});

test('missing, duplicated, timed out and inconsistent shard evidence fails closed', () => {
  const a = result(['a'], []);
  const b = result([], ['b']);
  for (const results of [[a], [a, a], [a, result(['c'], [])], [a, { ...b, timeout: 1 }],
    [a, { ...b, caught: 1, missed: 0 }], [a, { ...b, outcomes: b.outcomes.slice(1) }]]) {
    assert.throws(() => aggregate(['a', 'b'], results));
  }
  assert.throws(() => aggregate(['a', 'a'], [a]));
});

test('round-robin assignments span the patch within the Actions matrix limit', () => {
  for (const size of [0, 1, 64, 65, 9796, 20000]) {
    const matrix = shards(size);
    assert.ok(matrix.length <= 256);
    const assigned = new Set();
    for (const { index, total } of matrix) {
      assert.equal(total, matrix.length);
      for (let n = index; n < size; n += total) {
        assert.ok(!assigned.has(n));
        assigned.add(n);
      }
    }
    assert.equal(assigned.size, size);
  }
});

test('only viable mutants count and partial campaigns cannot pass', () => {
  const result = { caught: 4, missed: 1, unviable: 2, timeout: 0, total_mutants: 7 };
  assert.equal(score(7, result), 80);
  assert.equal(score(7, { ...result, caught: 3, missed: 2 }), 60);
  assert.throws(() => score(8, result));
  assert.throws(() => score(7, { ...result, timeout: 1 }));
  assert.throws(() => score(7, { ...result, missed: -1 }));
});
