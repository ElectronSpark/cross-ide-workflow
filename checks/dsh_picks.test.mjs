import { describe, test } from 'node:test';
import assert from 'node:assert/strict';

const invalidExecutors = [null, true, 1, {}, ['codex'], '', 'Codex', ' codex', 'deepseek', 'deepseek-harness\n'];
const invalidFlags = [null, 0, 1, '', 'false', 'true', [], {}];
const row = (run, executor, fallback) => ({ run, executor, fallback });
const pick = (executor, model, fallback) => ({ executor, model, fallback });

// Node 20 can run suite hooks even when every child is skipped by --test-name-pattern.
describe('summary', () => {
  test('empty history has zero counts', async () => {
    const { summarizePicks } = await import('../ops/deepseek/picks.mjs');
    assert.deepEqual(summarizePicks([]), { codex: 0, deepseek: 0, failovers: 0 });
  });

  test('counts each run once, including replays with different metadata', async () => {
    const { summarizePicks } = await import('../ops/deepseek/picks.mjs');
    const max = Number.MAX_SAFE_INTEGER;
    const rows = [
      { ...row(max, 'codex', true), metadata: { attempt: 1 } },
      row(1, 'deepseek-harness', false),
      row(2, 'codex', false),
      { ...row(max, 'codex', true), metadata: { attempt: 2 }, model: 'sample' },
      row(max - 1, 'codex', true),
      row(1, 'deepseek-harness', false),
    ];
    const before = structuredClone(rows);
    const expected = { codex: 3, deepseek: 1, failovers: 2 };
    assert.deepEqual(summarizePicks(rows), expected);
    assert.deepEqual(rows, before);
    assert.deepEqual(summarizePicks([...rows].reverse()), expected);
  });

  test('rejects a conflicting executor or fallback flag on a replay', async () => {
    const { summarizePicks } = await import('../ops/deepseek/picks.mjs');
    for (const conflict of [row(1, 'deepseek-harness', false), row(1, 'codex', true)]) {
      const rows = [row(1, 'codex', false), row(2, 'codex', true), conflict];
      const before = structuredClone(rows);
      assert.throws(() => summarizePicks(rows), TypeError);
      assert.deepEqual(rows, before);
    }
  });

  test('requires an array of complete records', async () => {
    const { summarizePicks } = await import('../ops/deepseek/picks.mjs');
    for (const value of [null, false, 1, '[]', {}, { length: 0 }, row(1, 'codex', false)]) {
      assert.throws(() => summarizePicks(value), TypeError, JSON.stringify(value));
    }
    for (const value of [null, true, 1, 'codex', [], {}, { executor: 'codex', fallback: false },
      { run: 2, fallback: false }, { run: 2, executor: 'codex' }]) {
      assert.throws(() => summarizePicks([row(1, 'codex', false), value]), TypeError, JSON.stringify(value));
    }
  });

  test('requires positive safe run numbers, exact executors and boolean flags even on replay', async () => {
    const { summarizePicks } = await import('../ops/deepseek/picks.mjs');
    const valid = row(1, 'codex', false);
    const invalidRuns = [null, false, true, '', '1', [1], {}, -1, 0, 1.5, Number.MAX_SAFE_INTEGER + 1];
    for (const [field, values] of Object.entries({ run: invalidRuns, executor: invalidExecutors, fallback: invalidFlags })) {
      for (const value of values) {
        const invalid = { ...valid, [field]: value };
        assert.throws(() => summarizePicks([invalid]), TypeError, JSON.stringify(invalid));
        assert.throws(() => summarizePicks([valid, invalid]), TypeError, JSON.stringify(invalid));
      }
    }
  });

  test('deepseek-harness cannot be a failover target', async () => {
    const { summarizeRoutedPicks } = await import('../ops/deepseek/routes.mjs');
    assert.throws(() => summarizeRoutedPicks([row(1, 'deepseek-harness', true)]), TypeError);
    const rows = [row(1, 'codex', true), row(2, 'deepseek-harness', false)];
    assert.deepEqual(summarizeRoutedPicks([...rows, ...rows]), { codex: 1, deepseek: 1, failovers: 1 });
    assert.throws(() => summarizeRoutedPicks([...rows, row(2, 'codex', false)]), TypeError);
  });
});

describe('label', () => {
  test('uses exact names and prefix, trimming only the edges of the model', async () => {
    const { describePick } = await import('../ops/deepseek/describe.mjs');
    for (const [executor, name] of [['codex', 'Codex'], ['deepseek-harness', 'DeepSeek Harness']]) {
      for (const fallback of [true, false]) {
        const value = {
          ...pick(executor, '\r\n  Sample  Model-1\t\n', fallback),
          name: 'unused', metadata: { note: 'ignored' },
        };
        const before = structuredClone(value);
        assert.equal(describePick(value), (fallback ? '已切换 · ' : '') + name + ' Sample  Model-1');
        assert.deepEqual(value, before);
      }
    }
  });

  test('requires a complete JSON object', async () => {
    const { describePick } = await import('../ops/deepseek/describe.mjs');
    for (const value of [null, true, 1, 'codex', [], [pick('codex', 'sample', false)], {},
      { model: 'sample', fallback: false }, { executor: 'codex', fallback: false },
      { executor: 'codex', model: 'sample' }]) {
      assert.throws(() => describePick(value), TypeError, JSON.stringify(value));
    }
  });

  test('rejects invalid executor, model and flag values without coercion', async () => {
    const { describePick } = await import('../ops/deepseek/describe.mjs');
    const invalidModels = [null, false, 1, ['sample'], {}, '', ' \t\r\n', '\u3000'];
    for (const [field, values] of Object.entries({ executor: invalidExecutors, model: invalidModels, fallback: invalidFlags })) {
      for (const value of values) {
        const invalid = { ...pick('codex', 'sample', false), [field]: value };
        assert.throws(() => describePick(invalid), TypeError, JSON.stringify(invalid));
      }
    }
  });

  test('rejects any CR or LF remaining after trimming', async () => {
    const { describePick } = await import('../ops/deepseek/describe.mjs');
    for (const separator of ['\r', '\n', '\r\n']) {
      const invalid = pick('codex', '  Sample' + separator + 'Model  ', true);
      const before = structuredClone(invalid);
      assert.throws(() => describePick(invalid), TypeError, JSON.stringify(invalid));
      assert.deepEqual(invalid, before);
    }
  });
});
