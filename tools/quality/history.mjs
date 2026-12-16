import { git, report } from './policy.mjs';

for (const days of [30, 90]) {
  const counts = new Map();
  const history = git('log', '--no-merges', '--numstat', '--format=', `--since=${days} days ago`,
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
}
