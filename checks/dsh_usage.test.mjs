import test from 'node:test';
import assert from 'node:assert/strict';
import { summarizeUsage } from '../ops/deepseek/usage.mjs';

const a = '0123456789abcdef'.repeat(4);
const b = a.slice(0, 63) + '0';
const max = Number.MAX_SAFE_INTEGER;
const row = (request_sha256, input_tokens, output_tokens) => ({ request_sha256, input_tokens, output_tokens });

test('empty history and a zero-token call have distinct call counts', () => {
  assert.deepEqual(summarizeUsage([]), { calls: 0, inputTokens: 0, outputTokens: 0, totalTokens: 0 });
  assert.deepEqual(summarizeUsage([row('0'.repeat(64), 0, 0)]),
    { calls: 1, inputTokens: 0, outputTokens: 0, totalTokens: 0 });
});

test('reconnect replays count once per full digest, independently of metadata and order', () => {
  const rows = [
    { ...row(a, 7, 2), metadata: { attempt: 1 } },
    row(b, 7, 2),
    { ...row(a, 7, 2), metadata: { attempt: 2 }, total_tokens: 999 },
    row('f'.repeat(64), 0, 5),
    row(b, 7, 2),
    row(a, 7, 2),
  ];
  const before = structuredClone(rows);
  const expected = { calls: 3, inputTokens: 14, outputTokens: 9, totalTokens: 23 };
  assert.deepEqual(summarizeUsage(rows), expected);
  assert.deepEqual(rows, before);
  assert.deepEqual(summarizeUsage([...rows].reverse()), expected);
  assert.deepEqual(summarizeUsage([row(a, 1, 0)]), { calls: 1, inputTokens: 1, outputTokens: 0, totalTokens: 1 });
});

test('conflicting replays reject the entire history even when totals agree', () => {
  for (const conflict of [row(a, 1, 3), row(a, 0, 4), row(a, 3, 0)]) {
    const rows = [row(a, 0, 3), row(b, 1, 1), row(a, 0, 3), conflict];
    const before = structuredClone(rows);
    assert.throws(() => summarizeUsage(rows), TypeError);
    assert.deepEqual(rows, before);
  }
});

test('history must be an array of complete JSON records', () => {
  for (const value of [null, false, 1, '[]', {}, row(a, 1, 2), { length: 0 }]) {
    assert.throws(() => summarizeUsage(value), TypeError);
  }
  for (const value of [null, true, 0, a, [], {}, { input_tokens: 1, output_tokens: 2 },
    { request_sha256: b, input_tokens: 1 }, { request_sha256: b, output_tokens: 2 }]) {
    assert.throws(() => summarizeUsage([row(a, 1, 2), value]), TypeError);
  }
});

test('request digests must be exactly 64 lowercase hexadecimal characters without coercion', () => {
  for (const digest of [null, false, 0, [a], {}, '', a.slice(1), a + '0', a.toUpperCase(),
    'g' + a.slice(1), a + '\n', ' ' + a]) {
    assert.throws(() => summarizeUsage([row(digest, 1, 2)]), TypeError, JSON.stringify(digest));
  }
});

test('both token counts must be nonnegative safe integers, including on replay', () => {
  for (const field of ['input_tokens', 'output_tokens']) {
    for (const value of [null, false, true, '', '0', [], [0], {}, -1, 0.5, max + 1]) {
      const invalid = { ...row(a, 0, 0), [field]: value };
      assert.throws(() => summarizeUsage([invalid]), TypeError, field + ' = ' + JSON.stringify(value));
      assert.throws(() => summarizeUsage([row(a, 0, 0), invalid]), TypeError);
    }
  }
});

test('deduplication precedes summation and the safe integer boundary is inclusive', () => {
  assert.deepEqual(summarizeUsage([row(a, max - 1, 0), row(b, 0, 1), row(a, max - 1, 0)]),
    { calls: 2, inputTokens: max - 1, outputTokens: 1, totalTokens: max });
  assert.deepEqual(summarizeUsage([row(a, 0, max), row(a, 0, max)]),
    { calls: 1, inputTokens: 0, outputTokens: max, totalTokens: max });
});

test('overflow in either subtotal or the combined total is a TypeError', () => {
  for (const rows of [
    [row(a, max, 0), row(b, 1, 0)],
    [row(a, 0, max), row(b, 0, 1)],
    [row(a, max, 1)],
    [row(a, max - 1, 0), row(b, 0, 2)],
  ]) {
    assert.throws(() => summarizeUsage(rows), TypeError);
  }
});
