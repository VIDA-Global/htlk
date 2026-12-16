import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { policy, report } from './policy.mjs';

export function score(expected, { caught, missed, unviable, timeout, total_mutants: total }) {
  if (![caught, missed, unviable, total].every(n => Number.isSafeInteger(n) && n >= 0)
      || timeout !== 0 || total !== expected || caught + missed + unviable !== total) {
    throw new Error('Incomplete mutation results');
  }
  if (caught + missed === 0) return null;
  return 100 * caught / (caught + missed);
}

if (import.meta.main) {
  const args = ['mutants', '--workspace', '--all-features', '--in-diff', process.argv[2]];
  const planned = JSON.parse(execFileSync('cargo', [...args, '--list', '--json'], { maxBuffer: 64 * 1024 ** 2 }));
  if (!Array.isArray(planned)) throw new Error('Invalid mutation discovery');
  if (!planned.length) report('No mutation candidates in this patch.');
  else {
    const { status } = spawnSync('cargo', [...args, '--test-workspace=true', '--', '--lib', '--locked'], { stdio: 'inherit' });
    if (![0, 2].includes(status)) throw new Error(`Mutation run failed: ${status}`);
    const results = JSON.parse(readFileSync('mutants.out/outcomes.json'));
    const percent = score(planned.length, results);
    report(`Mutation score: ${percent ?? 'n/a'} (${results.caught} caught, ${results.missed} missed, ${results.unviable} unviable)`);
    if (percent !== null && percent < policy.min.mutation) process.exitCode = 1;
  }
}
