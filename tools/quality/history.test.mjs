import { test } from 'node:test';
import assert from 'node:assert/strict';
import { hotspots } from './history.mjs';

test('hotspots combine frequency and complexity, excluding deleted files', () => {
  const counts = new Map([['deleted', { edits: 100 }], ['a', { edits: 2 }], ['b', { edits: 5 }]]);
  const ranked = hotspots(counts, { a: 10, b: 5, unchanged: 200 });
  assert.deepEqual(ranked.map(({ path, score }) => [path, score]), [['b', 0.5], ['a', 0.4]]);
  assert.deepEqual(hotspots(counts, {}), []);
});
