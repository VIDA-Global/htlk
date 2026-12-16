import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { report } from './policy.mjs';

export function findings({ runs }) {
  if (!runs?.length) throw new Error('Missing SARIF runs');
  const high = [];
  for (const run of runs) {
    const rules = new Map([run.tool.driver, ...run.tool.extensions ?? []]
      .flatMap(tool => tool.rules ?? []).map(rule => [rule.id, rule]));
    if (!rules.size || !Array.isArray(run.results) || run.invocations?.some(i => !i.executionSuccessful)) {
      throw new Error('Incomplete CodeQL analysis');
    }
    for (const result of run.results) {
      const rule = rules.get(result.ruleId);
      if (!rule) throw new Error(`Unknown rule ${result.ruleId}`);
      const severity = Number(rule.properties?.['security-severity'] ?? 0);
      if (!Number.isFinite(severity)) throw new Error('Invalid severity');
      if (severity >= 7) high.push(`${rule.id}: ${result.locations?.[0]?.physicalLocation?.artifactLocation?.uri}`);
    }
  }
  return high;
}

if (import.meta.main) {
  const directory = process.argv[2];
  const reports = readdirSync(directory).filter(name => name.endsWith('.sarif'));
  if (!reports.length) throw new Error('Missing CodeQL report');
  const high = reports.flatMap(name => findings(JSON.parse(readFileSync(join(directory, name)))));
  report(`High/critical CodeQL results: ${high.length}\n${high.join('\n')}`);
  if (high.length) process.exitCode = 1;
}
