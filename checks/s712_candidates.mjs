import assert from 'node:assert/strict';
import { runInNewContext } from 'node:vm';

const codex = 'codex';
const deepseek = 'deepseek-harness';
const maxRun = Number.MAX_SAFE_INTEGER;

function assertEncoding(encodeRun, source, run, executor) {
  const encoded = encodeRun(source);
  assert.notStrictEqual(encoded, source);
  assert.deepEqual(new Set(Reflect.ownKeys(encoded)), new Set(['run', 'executor']));
  assert.equal(encoded.run, run);
  assert.equal(encoded.executor, executor);
}

export function assertWriter(encodeRun) {
  const source = Object.freeze({ run: 19, executor: codex });
  assertEncoding(encodeRun, source, '19', codex);
  assert.deepEqual(source, { run: 19, executor: codex });

  const extra = Object.freeze({ run: maxRun, executor: deepseek, irrelevant: 'fixture' });
  assertEncoding(encodeRun, extra, String(maxRun), deepseek);
  assert.deepEqual(extra, { run: maxRun, executor: deepseek, irrelevant: 'fixture' });

  const foreign = runInNewContext(
    `Object.freeze(JSON.parse('{"run":1,"executor":"codex","irrelevant":"fixture"}'))`,
  );
  assert.notStrictEqual(Object.getPrototypeOf(foreign), Object.prototype);
  assertEncoding(encodeRun, foreign, '1', codex);
  assertEncoding(encodeRun, Object.freeze({ run: 7, executor: deepseek }), '7', deepseek);

  for (const run of [0, -1, 1.5, maxRun + 1, '19', null]) {
    assert.throws(() => encodeRun({ run, executor: codex }), TypeError);
  }
  for (const row of [null, [], 'row', {}, { run: 19 }, { run: 19, executor: 'unknown' }]) {
    assert.throws(() => encodeRun(row), TypeError);
  }
}

export function assertCounter(countRuns) {
  const first = Object.freeze({ run: '19', executor: codex, irrelevant: 1 });
  const duplicate = Object.freeze({ run: '19', executor: codex, irrelevant: 2 });
  const bound = Object.freeze({ run: String(maxRun), executor: deepseek });
  const rows = Object.freeze([first, duplicate, bound]);
  assert.equal(countRuns([]), 0);
  assert.equal(countRuns(rows), 2);
  assert.deepEqual(rows, [
    { run: '19', executor: codex, irrelevant: 1 },
    { run: '19', executor: codex, irrelevant: 2 },
    { run: String(maxRun), executor: deepseek },
  ]);
  assert.throws(() => countRuns([first, { run: '19', executor: deepseek }]), TypeError);

  const foreign = runInNewContext(`Object.freeze(JSON.parse(
    '[{"run":"1","executor":"codex"},{"run":"7","executor":"deepseek-harness"},'
    + '{"run":"1","executor":"codex","irrelevant":true}]'
  ).map(row => Object.freeze(row)))`);
  assert.notStrictEqual(Object.getPrototypeOf(foreign), Array.prototype);
  assert.notStrictEqual(Object.getPrototypeOf(foreign[0]), Object.prototype);
  assert.equal(countRuns(foreign), 2);

  for (const run of [19, '0', '-19', '+19', '019', '19.0', '1e1', ' 19', '19\n', '１９', '',
                     String(maxRun + 1)]) {
    assert.throws(() => countRuns([{ run, executor: codex }]), TypeError);
  }
  for (const row of [null, [], 'row', {}, { run: '19' }, { run: '19', executor: 'unknown' }]) {
    assert.throws(() => countRuns([row]), TypeError);
  }
  class NonRecord {}
  const nonRecords = [
    ['Date', new Date(0)],
    ['Map', new Map()],
    ['class instance', new NonRecord()],
    ['array with Object.prototype', Object.setPrototypeOf([], Object.prototype)],
  ];
  for (const [kind, row] of nonRecords) {
    Object.assign(row, { run: '7', executor: codex });
    assert.throws(() => countRuns([row]), TypeError, `${kind} must be rejected as a run record`);
  }
  assert.throws(() => countRuns(first), TypeError);
}

export function assertIntegration(encodeRun, countRuns) {
  const inputs = Object.freeze([
    Object.freeze({ run: 19, executor: codex }),
    Object.freeze({ run: 19, executor: codex, irrelevant: 'repeat' }),
    Object.freeze({ run: maxRun, executor: deepseek }),
  ]);
  const total = writer => countRuns(inputs.map(row => writer(row)));
  assert.equal(total(encodeRun), 2);

  const oldWriter = ({ run, executor }) => ({ run, executor });
  assert.throws(() => total(oldWriter), TypeError, '旧 writer 输出数字，无法通过接口验收');
}
