import { readFileSync } from 'node:fs';
import { relative } from 'node:path';
import { git, policy, report } from './policy.mjs';

export function patch(diff, lcov) {
  const files = new Map();
  let hits;
  for (const line of lcov.split('\n')) {
    if (line.startsWith('SF:')) {
      const file = relative('.', line.slice(3));
      if (hits || files.has(file)) throw new Error(`Invalid LCOV record: ${file}`);
      hits = new Map();
      files.set(file, hits);
    } else if (line.startsWith('DA:')) {
      const match = /^DA:(\d+),(\d+)(?:,.*)?$/.exec(line);
      if (!hits || !match || hits.has(+match[1])) throw new Error(`Invalid LCOV line: ${line}`);
      hits.set(+match[1], +match[2]);
    } else if (line === 'end_of_record') hits = undefined;
  }
  if (hits || !files.size) throw new Error('Incomplete LCOV');
  let file, total = 0;
  const missed = [];
  for (const line of diff.split('\n')) {
    if (line.startsWith('+++ b/')) file = line.slice(6);
    if (!line.startsWith('@@ ')) continue;
    const [, start, length = '1'] = /^@@ -[\d,]+ \+(\d+)(?:,(\d+))? @@/.exec(line);
    if (!+length) continue;
    const lines = files.get(file);
    if (!lines?.size) throw new Error(`Missing LCOV evidence for ${file}`);
    for (let i = +start; i < +start + +length; i++) {
      if (!lines.has(i)) continue;
      total++;
      if (!lines.get(i)) missed.push(`${file}:${i}`);
    }
  }
  return { total, missed };
}

if (import.meta.main) {
  const diff = git('diff', '--no-color', '--no-ext-diff', '-U0', process.argv[2], 'HEAD', '--', 'crates/*/src/*.rs', 'src/*.rs');
  const { total, missed } = patch(diff, readFileSync(process.argv[3], 'utf8'));
  report(`Patch coverage: ${total - missed.length}/${total} mapped lines. Missed: ${missed.join(', ') || 'none'}`);
  if (100 * (total - missed.length) < policy.min.patch * total) process.exitCode = 1;
}
