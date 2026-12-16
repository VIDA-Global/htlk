import { execFileSync } from 'node:child_process';
import { appendFileSync, readFileSync } from 'node:fs';

export const git = (...args) => execFileSync('git', args, { encoding: 'utf8', maxBuffer: 64 * 1024 ** 2 });
export const policy = JSON.parse(readFileSync(new URL('policy.json', import.meta.url)));
export function report(message) {
  console.log(message);
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${message}\n`);
}

export function compare(previous, current, path = '') {
  for (const [key, value] of Object.entries(previous)) {
    const name = `${path}/${key}`;
    const next = current?.[key];
    if (typeof value === 'object') compare(value, next, name);
    else {
      const ceiling = path === '/max' || key === 'max_uncovered_lines';
      if (!Number.isFinite(next) || next < 0 || (ceiling ? next > value : next < value)) {
        throw new Error(`Missing or weakened limit ${name}: ${value} → ${next}`);
      }
    }
  }
}

export function verify(base) {
  if (!/^[a-f0-9]{40}$/.test(base)) throw new Error('Expected base commit SHA');
  for (const file of ['tools/quality/policy.json', 'tools/coverage-thresholds.json', 'tools/coverage-branch-thresholds.json']) {
    compare(JSON.parse(git('show', `${base}:${file}`)), JSON.parse(readFileSync(file)));
  }
  report(`Policy checked against ${base}`);
}

if (import.meta.main) verify(process.argv[2]);
