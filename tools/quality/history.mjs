import { readFileSync } from 'node:fs';
import { git, report } from './policy.mjs';

export function hotspots(counts, complexity) {
  const files = [...counts].filter(([path]) => complexity[path] > 0);
  const maxComplexity = Math.max(...files.map(([path]) => complexity[path]));
  const maxEdits = Math.max(...files.map(([, item]) => item.edits));
  return files.map(([path, { edits }]) => ({
    path, edits, complexity: complexity[path],
    score: (complexity[path] / maxComplexity) * (edits / maxEdits),
  })).sort((a, b) => b.score - a.score || a.path.localeCompare(b.path));
}

function summarize(days, complexity) {
  const counts = new Map();
  const history = git('log', '--no-merges', '--no-renames', '--numstat', '--format=', `--since=${days} days ago`,
    '--', 'src/*.rs', 'crates/*/src/*.rs');
  for (const line of history.split('\n')) {
    const [added, deleted, path] = line.split('\t');
    if (!path || added === '-') continue;
    const item = counts.get(path) ?? { edits: 0, churn: 0 };
    item.edits++;
    item.churn += Number(added) + Number(deleted);
    counts.set(path, item);
  }
  const top = [...counts].sort((a, b) => b[1].churn - a[1].churn).slice(0, 10);
  report(`### ${days}-day Rust churn (added + deleted)\n` + top.map(([path, item]) =>
    `- \`${path}\`: ${item.churn} lines in ${item.edits} commits`).join('\n'));
  if (complexity) {
    const ranked = hotspots(counts, complexity).slice(0, 10);
    report(`### ${days}-day Rust hotspots (advisory)\n` + ranked.map(item =>
      `- \`${item.path}\`: ${item.score.toFixed(3)} (${item.complexity} complexity, ${item.edits} commits)`
    ).join('\n'));
  }
}

if (import.meta.main) {
  const complexity = process.argv[2] && JSON.parse(readFileSync(process.argv[2]));
  for (const days of [30, 90, 180]) summarize(days, complexity);
}
