import { summarizePicks } from './picks.mjs';

// Apply the host's current one-way failover policy separately from event deduplication.
export function summarizeRoutedPicks(rows) {
  const counts = summarizePicks(rows);
  for (const row of rows) {
    if (row.fallback && row.executor !== 'codex') {
      throw new TypeError('only Codex can receive a failover under model-policy-v1');
    }
  }
  return counts;
}
