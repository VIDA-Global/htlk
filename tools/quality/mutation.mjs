import { spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { policy, report } from './policy.mjs';

export function score(expected, { caught, missed, unviable, timeout, total_mutants: total }) {
  if (![caught, missed, unviable, total].every(n => Number.isSafeInteger(n) && n >= 0)
      || timeout !== 0 || total !== expected || caught + missed + unviable !== total) {
    throw new Error('Incomplete mutation results');
  }
  if (caught + missed === 0) return null;
  return 100 * caught / (caught + missed);
}

const args = patch => ['mutants', '--workspace', '--all-features', '--in-diff', patch];
const read = path => JSON.parse(readFileSync(path, 'utf8'));

function discover(patch) {
  if (!readFileSync(patch).length) return [];
  const result = spawnSync('cargo', [...args(patch), '--list', '--json'], {
    encoding: 'utf8', maxBuffer: 64 * 1024 ** 2,
  });
  if (result.stderr) process.stderr.write(result.stderr);
  return inventory(result);
}

export function inventory({ status, stdout, stderr, error }) {
  if (error) throw error;
  if (status !== 0) throw new Error(`Mutation discovery failed: ${status}`);
  // cargo-mutants 27.1 emits only this diagnostic for test-only source diffs.
  if (!stdout.trim() && /^[ \t]*INFO +No mutants to filter[ \t]*$/m.test(stderr)) return [];
  return JSON.parse(stdout).map(candidate => candidate.name);
}

export function shards(count) {
  // GitHub Actions allows at most 256 jobs in one matrix.
  const total = Math.min(256, Math.ceil(count / 64));
  return Array.from({ length: total }, (_, index) => ({ index, total }));
}

function run(patch, options = []) {
  const { status } = spawnSync('cargo', [...args(patch), ...options, '--test-workspace=true', '--', '--lib', '--locked'], { stdio: 'inherit' });
  if (![0, 2].includes(status)) throw new Error(`Mutation run failed: ${status}`);
}

export function aggregate(names, results) {
  const pending = new Set(names);
  if (pending.size !== names.length || names.some(name => typeof name !== 'string' || !name)) {
    throw new Error('Invalid mutation discovery');
  }
  const totals = { caught: 0, missed: 0, unviable: 0, timeout: 0, total_mutants: 0 };
  for (const result of results) {
    const counts = { CaughtMutant: 0, MissedMutant: 0, Unviable: 0 };
    let baseline = false;
    for (const { scenario, summary } of result.outcomes) {
      if (scenario === 'Baseline' && summary === 'Success' && !baseline) {
        baseline = true;
        continue;
      }
      if (!Object.hasOwn(counts, summary) || !pending.delete(scenario?.Mutant?.name)) {
        throw new Error('Unexpected or repeated mutation outcome');
      }
      counts[summary]++;
    }
    if (!baseline || result.caught !== counts.CaughtMutant || result.missed !== counts.MissedMutant ||
        result.unviable !== counts.Unviable) throw new Error('Invalid shard evidence');
    score(result.outcomes.length - 1, result);
    for (const key of Object.keys(totals)) totals[key] += result[key];
  }
  const percent = score(names.length, totals);
  return { ...totals, percent };
}

function enforce(names, results) {
  const { percent, caught, missed, unviable } = aggregate(names, results);
  report(`Mutation score: ${percent ?? 'n/a'} (${caught} caught, ${missed} missed, ${unviable} unviable)`);
  if (percent !== null && percent < policy.min.mutation) process.exitCode = 1;
}

if (import.meta.main) {
  const [command, path, shard] = process.argv.slice(2);
  if (command === 'plan') {
    const names = discover(path);
    writeFileSync('plan.json', JSON.stringify(names));
    console.log(`matrix=${JSON.stringify(shards(names.length))}`);
  } else if (command === 'shard') {
    run(path, ['--shard', shard, '--sharding', 'round-robin']);
  } else if (command === 'merge') {
    const names = read(join(path, 'mutation-plan', 'plan.json'));
    enforce(names, shards(names.length).map(({ index }) => read(join(path, `mutation-${index}`, 'outcomes.json'))));
  } else {
    const names = discover(command);
    if (names.length) run(command);
    enforce(names, names.length ? [read('mutants.out/outcomes.json')] : []);
  }
}
