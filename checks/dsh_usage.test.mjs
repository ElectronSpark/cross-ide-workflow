import test from 'node:test';
import assert from 'node:assert/strict';
import { reconcileUsage, summarizeUsage } from '../ops/deepseek/usage.mjs';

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

const model = 'deepseek-v4-pro';
const display = (calls, totalTokens) => ({ calls, totalTokens });
const account = (sha, input, output) => ({ provider: 'deepseek-account', model, ...row(sha, input, output) });

function original(run, job, usage, executor = 'deepseek-harness') {
  const common = { run, job, group: job, attempt: 1, permit: 9, phase: 'work' };
  const bind = { epoch: 'host-epoch', fence: run, input_sha256: 'a'.repeat(64) };
  const started = { started_sha256: 'b'.repeat(64) };
  return {
    reserve: { ...common, event: 'reserved', facts: { ...bind, executor, selection: { executor, model } } },
    launch: { ...common, event: 'launched', facts: { ...started, wrapper: true } },
    uncertain: { ...common, event: 'uncertain', facts: { ...bind, ...started, present: false } },
    receipt: { ...common, event: 'receipt', facts: { ...bind, ...started, result_sha256: 'c'.repeat(64),
      provider: usage, transport_ok: true, valid: true } },
  };
}

test('same-window totals never assign missing usage to a started or uncertain run', () => {
  const done = original(100, 94, account(a, 7, 2));
  const pending = original(101, 95);
  const queued = original(102, 96);
  const interrupted = original(103, 101);
  const operations = [done.reserve, done.launch, done.receipt, pending.reserve, pending.launch,
    queued.reserve, interrupted.reserve, interrupted.launch, interrupted.uncertain];
  const before = structuredClone(operations);
  const result = reconcileUsage(operations, display(2, 103));
  const expected = {
    confirmed: { calls: 1, inputTokens: 7, outputTokens: 2, totalTokens: 9 },
    unresolved: [{ run: 101, job: 95, attempt: 1, stage: 'launched' },
      { run: 102, job: 96, attempt: 1, stage: 'reserved' },
      { run: 103, job: 101, attempt: 1, stage: 'uncertain' }],
    difference: display(1, 94),
  };
  assert.deepEqual(result, expected);
  assert.deepEqual(reconcileUsage([...operations].reverse(), display(2, 103)), expected);
  assert.deepEqual(operations, before);
  assert.deepEqual(reconcileUsage(operations, display(1, 9)).unresolved, expected.unresolved);
  assert.deepEqual(reconcileUsage(operations, display(0, 0)).difference, display(-1, -9));
  assert.doesNotMatch(JSON.stringify(result), new RegExp(a));
});

test('confirmed account usage excludes non-Harness work, reviews, and orphan receipts', () => {
  const codex = original(104, 2, account(a, 2, 3), 'codex');
  const review = original(105, 3, account(a, 2, 3));
  const orphan = original(106, 4, account(a, 2, 3));
  const mismatched = original(107, 5, { ...account(a, 2, 3), provider: 'elsewhere' });
  const result = reconcileUsage([
    ...Object.values(codex), ...Object.values(review).map((row) => ({ ...row, phase: 'review' })),
    orphan.launch, orphan.receipt, ...Object.values(mismatched),
  ], display(3, 15));
  assert.deepEqual(result.confirmed, { calls: 0, inputTokens: 0, outputTokens: 0, totalTokens: 0 });
  assert.deepEqual(result.unresolved, [{ run: 107, job: 5, attempt: 1, stage: 'receipt-without-usage' }]);
  assert.deepEqual(result.difference, display(3, 15));
});

test('a receipt must match the original operation and its launched inputs', () => {
  const run = original(108, 6, account(a, 2, 3));
  for (const change of [
    { job: 7 }, { group: 7 }, { attempt: 2 }, { permit: 10 }, { run: 109 },
    { facts: { ...run.receipt.facts, started_sha256: b } },
    { facts: { ...run.receipt.facts, fence: 6 } },
    { facts: { ...run.receipt.facts, epoch: 'different' } },
    { facts: { ...run.receipt.facts, input_sha256: a } },
  ]) {
    const result = reconcileUsage([run.reserve, run.launch, run.uncertain, { ...run.receipt, ...change }], display(1, 5));
    assert.equal(result.confirmed.calls, 0);
    assert.deepEqual(result.unresolved, [{ run: 108, job: 6, attempt: 1, stage: 'uncertain' }]);
  }
  const incomplete = reconcileUsage([run.reserve, run.receipt], display(1, 5));
  assert.equal(incomplete.confirmed.calls, 0);
  assert.equal(incomplete.unresolved[0].stage, 'reserved');
});

test('a recovered receipt resolves the run and replays deduplicate by provider digest', () => {
  const first = original(110, 7, account(a, 1, 2));
  const replay = original(111, 7, account(a, 1, 2));
  first.receipt.facts.valid = false;
  const operations = [...Object.values(first), ...Object.values(replay), replay.receipt];
  const result = reconcileUsage(operations, display(1, 3));
  assert.deepEqual(result.confirmed, { calls: 1, inputTokens: 1, outputTokens: 2, totalTokens: 3 });
  assert.deepEqual(result.unresolved, []);
  replay.receipt.facts.provider = account(a, 2, 1);
  assert.throws(() => reconcileUsage(operations, display(1, 3)), TypeError);
  const conflicting = { ...first.receipt, facts: { ...first.receipt.facts, provider: account(b, 1, 2) } };
  assert.throws(() => reconcileUsage([...Object.values(first), conflicting], display(2, 6)), TypeError);
});

test('provider exhaustion and incomplete usage never count as confirmed zero-token calls', () => {
  const run = original(112, 8, { provider: 'deepseek-account', model, account_exhaustion: {} });
  run.receipt.facts.transport_ok = false;
  const result = reconcileUsage(Object.values(run), display(1, 0));
  assert.equal(result.confirmed.calls, 0);
  assert.deepEqual(result.unresolved, [{ run: 112, job: 8, attempt: 1, stage: 'receipt-without-usage' }]);
  run.receipt.facts.provider = { provider: 'deepseek-account', model, request_sha256: a, input_tokens: 1 };
  run.receipt.facts.transport_ok = true;
  assert.throws(() => reconcileUsage(Object.values(run), display(1, 1)), TypeError);
});

test('display totals require integers and contradictory reservations fail closed', () => {
  for (const totals of [null, [], display(-1, 0), display(0, 1.5), display(max + 1, 0), display('1', 2)]) {
    assert.throws(() => reconcileUsage([], totals), TypeError);
  }
  const run = original(113, 9, account(a, 1, 2));
  assert.throws(() => reconcileUsage([run.reserve, { ...run.reserve, job: 10 }], display(1, 3)), TypeError);
});

test('retired dispatch keeps the original charge open and rejects conflicting receipts', () => {
  const p = original(120, 99, account(a, 1, 2));
  const hold = { ...p.uncertain, event: 'cost_pending', facts: { ...p.uncertain.facts,
    process_exited: true, provider: { charge: 'pending' } } };
  const ops = [p.reserve, p.launch, p.uncertain, hold];
  const r = reconcileUsage(ops, display(1, 3));
  assert.deepEqual(r.unresolved, [{ run: 120, job: 99, attempt: 1, stage: 'cost_pending' }]);
  assert.equal(r.confirmed.calls, 0);
  assert.throws(() => reconcileUsage([...ops, p.receipt], display(1, 3)), TypeError);
  assert.throws(() => reconcileUsage([p.reserve, p.launch, hold], display(1, 3)), TypeError);
});
