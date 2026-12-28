export function summarizePicks(rows) {
  if (!Array.isArray(rows)) {
    throw new TypeError('rows must be an array');
  }

  const seen = new Map();
  const result = { codex: 0, deepseek: 0, failovers: 0 };

  for (const row of rows) {
    if (row === null || typeof row !== 'object' || Array.isArray(row)) {
      throw new TypeError('row must be an object');
    }

    if (
      !Object.hasOwn(row, 'run') ||
      !Object.hasOwn(row, 'executor') ||
      !Object.hasOwn(row, 'fallback')
    ) {
      throw new TypeError('row is missing a required field');
    }

    const { run, executor, fallback } = row;

    if (!Number.isSafeInteger(run) || run <= 0) {
      throw new TypeError('run must be a positive safe integer');
    }

    if (executor !== 'codex' && executor !== 'deepseek-harness') {
      throw new TypeError('executor must be "codex" or "deepseek-harness"');
    }

    if (typeof fallback !== 'boolean') {
      throw new TypeError('fallback must be a boolean');
    }

    if (seen.has(run)) {
      const previous = seen.get(run);
      if (previous.executor !== executor || previous.fallback !== fallback) {
        throw new TypeError('conflicting records for the same run');
      }
      continue;
    }

    seen.set(run, { executor, fallback });

    if (executor === 'codex') {
      result.codex += 1;
    } else {
      result.deepseek += 1;
    }

    if (fallback) {
      result.failovers += 1;
    }
  }

  return result;
}
