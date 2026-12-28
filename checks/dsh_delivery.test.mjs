import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  bindingFor, createDelivery, fileStore, memoryStore, offlineAdapter, runOfflineCheck,
} from '../ops/deepseek/delivery.mjs';

const sample = Object.freeze({ project: 'demo', job: 'task-1', actor: 'writer', reviewer: 'reader',
  actorContext: 'A', reviewerContext: 'B', epoch: 1, operation: 'op-1', material: '仅供合成模拟' });
const approve = request => ({ ...bindingFor(request), approved: true, expiresAt: 2000 });
const receipt = { ...bindingFor(sample), candidateSha256: 'b'.repeat(64) };
const proof = { ...receipt, clean: true, verdict: 'pass', evidenceSha256: 'c'.repeat(64) };
const next = { ...sample, job: 'task-2', operation: 'op-2' };
const op = sample.operation;

function fixture(mode = 'pending', store = memoryStore()) {
  const adapter = offlineAdapter(mode);
  const options = { adapter, store, epoch: 1, clock: () => 1000 };
  const service = createDelivery(options);
  return { adapter, service, options, send: () => service.dispatch(sample, approve(sample)) };
}

function freshDir(t) {
  const root = realpathSync.native(tmpdir());
  const dir = mkdtempSync(join(root, 'km-dsh-delivery-'));
  t.after(() => {
    assert.equal(dirname(resolve(dir)), root);
    rmSync(dir, { recursive: true });
  });
  return dir;
}

test('self check is repeatable and exposes only synthetic status', () => {
  for (let i = 0; i < 2; i++) {
    assert.deepEqual(runOfflineCheck(), { ok: true, simulated: true, dispatches: 1, status: 'reviewed' });
  }
  assert.throws(() => offlineAdapter('network'), /offline_only/);
  const fake = { send() { assert.fail('foreign send called'); } };
  assert.throws(() => createDelivery({ adapter: fake, epoch: 1 }), /offline_only/);
});

test('strict identifiers, distinct actors and contexts, well-formed bounded material', () => {
  for (const patch of [{ epoch: '1' }, { job: ' task' }, { operation: '../out' }, { reviewer: 'WRITER' },
    { reviewerContext: 'a' }, { model: 'remote' }, { material: ' ' }, { material: '\0' },
    { material: '\ud800' }, { material: '语'.repeat(5500) }]) {
    assert.throws(() => bindingFor({ ...sample, ...patch }), /invalid_|independent_review/);
  }
  assert.match(bindingFor({ ...sample, material: 'a'.repeat(16384) }).materialSha256, /^[a-f0-9]{64}$/);
});

test('approval is affirmative, exact, unexpired, current and limited to its own job', () => {
  const { service, adapter } = fixture();
  const permit = approve(sample);
  for (const bad of [undefined, {}, { ...permit, approved: 1 }, { ...permit, approved: false },
    { ...permit, expiresAt: 1000 }, { ...permit, extra: 'private' }, approve(next)]) {
    assert.throws(() => service.dispatch(sample, bad), /approval_/);
  }
  for (const k of Object.keys(receipt)) {
    assert.throws(() => service.dispatch(sample, { ...permit, [k]: 'other' }), /approval_required/);
  }
  const stale = { ...sample, epoch: 2 };
  assert.throws(() => service.dispatch(stale, approve(stale)), /stale_epoch/);
  assert.throws(() => service.lookup(op), /unknown_operation/);
  assert.equal(adapter.dispatches, 0);
});

test('reservation is immutable, identical replay has one effect, alias operations are held', () => {
  const { service, send, adapter } = fixture('received');
  const row = send();
  row.status = 'spoofed';
  assert.equal(send().status, 'received');
  for (const patch of [{ project: 'alternate' }, { job: 'different' }, { material: sample.material + ' ' },
    { actor: 'other' }, { reviewerContext: 'C' }, { epoch: 2 }]) {
    const other = { ...sample, ...patch };
    assert.throws(() => service.dispatch(other, approve(other)), /operation_conflict/);
  }
  assert.throws(() => service.dispatch(sample, { ...approve(sample), expiresAt: 3000 }), /operation_conflict/);
  const alias = { ...sample, operation: 'alt' };
  assert.throws(() => service.dispatch(alias, approve(alias)), /job_already_reserved/);
  assert.equal(adapter.dispatches, 1);
});

test('review binds the frozen candidate, clean review context and evidence', () => {
  const { service, adapter, send } = fixture();
  send();
  assert.throws(() => service.review(op, proof), /review_unavailable/);
  adapter.settle(op, receipt);
  assert.equal(service.reconcile(op).status, 'received');
  for (const patch of [{ reviewer: sample.actor }, { reviewerContext: sample.actorContext },
    { clean: false }, { materialSha256: 'f'.repeat(64) }, { candidateSha256: 'e'.repeat(64) },
    { evidenceSha256: '' }, { verdict: 'accept' }, { extra: 'omitted' }]) {
    assert.throws(() => service.review(op, { ...proof, ...patch }), /review_mismatch/);
  }
  const rejection = { ...proof, verdict: 'fail' };
  const result = service.review(op, rejection);
  assert.equal(result.status, 'returned');
  assert.deepEqual(service.review(op, rejection), result);
  assert.throws(() => service.review(op, proof), /review_conflict/);
  assert.equal(service.reconcile(op).status, 'returned');
  assert.equal(send().status, 'returned');
  assert.equal(adapter.dispatches, 1);
});

test('crossed, malformed or verbose receipts stay unresolved and never leak payloads', () => {
  for (const patch of [{ epoch: 2 }, { operation: 'different' }, { project: 'other' },
    { materialSha256: 'd'.repeat(64) }, { candidateSha256: 'fake' }, { detail: 'private'.repeat(5000) }]) {
    const { service, adapter, send } = fixture('disconnected');
    send();
    adapter.settle(op, { ...receipt, ...patch });
    assert.throws(() => service.reconcile(op), { message: 'receipt_mismatch' });
    assert.equal(send().status, 'disconnected');
    assert.equal(adapter.dispatches, 1);
  }
});

for (const mode of ['cancelled', 'timeout', 'quota']) {
  test(mode + ' cannot trigger blind resubmission or late approval', () => {
    const { service, send, adapter } = fixture(mode === 'cancelled' ? 'pending' : mode);
    send();
    if (mode === 'cancelled') service.cancel(op);
    assert.equal(send().status, mode);
    adapter.settle(op, receipt);
    const row = service.reconcile(op);
    assert.equal(row.status, mode === 'quota' ? 'quota' : 'quarantined');
    if (mode !== 'quota') assert.equal(row.reason, mode);
    assert.throws(() => service.review(op, proof), /review_unavailable/);
    assert.equal(send().status, row.status);
    assert.equal(adapter.dispatches, 1);
  });
}

test('deadline applies at equality, even when proof comes after restart', () => {
  const { adapter, send, options } = fixture();
  send();
  const service = createDelivery({ ...options, clock: () => 2000 });
  assert.equal(service.reconcile(op).status, 'timeout');
  adapter.settle(op, receipt);
  assert.equal(service.reconcile(op).reason, 'timeout');
  assert.equal(adapter.dispatches, 1);
});

test('epoch changes fence old writers and quarantine previous generation receipts', () => {
  const { adapter, send, options } = fixture();
  send();
  const newer = createDelivery({ ...options, epoch: 2 });
  assert.throws(send, /stale_epoch/);
  adapter.settle(op, receipt);
  assert.equal(newer.reconcile(op).reason, 'stale_epoch');
  const alias = { ...sample, epoch: 2, operation: 'alt' };
  assert.throws(() => newer.dispatch(alias, approve(alias)), /job_already_reserved/);
  assert.equal(adapter.dispatches, 1);
});

test('restart recovers original reservation, disable persists, receipt remains recoverable', t => {
  const dir = freshDir(t);
  const first = fixture('disconnected', fileStore(dir, { initialize: true }));
  assert.equal(first.send().status, 'disconnected');
  first.service.disable();
  const second = fixture('pending', fileStore(dir));
  assert.equal(second.send().status, 'disconnected');
  assert.throws(() => second.service.dispatch(next, approve(next)), /disabled/);
  second.adapter.settle(op, receipt);
  assert.equal(second.service.reconcile(op).status, 'received');
  assert.equal(second.service.review(op, proof).status, 'reviewed');
  assert.equal(first.service.lookup(op).status, 'reviewed');
  assert.equal(first.adapter.dispatches + second.adapter.dispatches, 1);
  for (const path of readdirSync(dir)) {
    assert.equal(readFileSync(join(dir, path), 'utf8').includes(sample.material), false);
  }
});

test('damaged, missing or unexpected records never start a fresh ledger', t => {
  assert.throws(() => fileStore('.'), /private_directory_required/);
  assert.throws(() => fileStore(fileURLToPath(new URL('../ops/', import.meta.url))), /private_directory_required/);
  const dir = freshDir(t);
  assert.throws(() => fileStore(dir), /offline_store_unavailable/);
  const { send, adapter } = fixture('pending', fileStore(dir, { initialize: true }));
  send();
  assert.throws(() => fileStore(dir, { initialize: true }), /offline_store_unavailable/);
  const tail = join(dir, readdirSync(dir).sort().at(-2));
  unlinkSync(tail);
  assert.throws(() => fileStore(dir), { message: 'offline_store_unavailable' });
  writeFileSync(tail, '{}');
  assert.throws(send, { message: 'offline_store_unavailable' });
  assert.throws(() => fileStore(dir), { message: 'offline_store_unavailable' });
  assert.equal(adapter.dispatches, 1);
});

test('a second writer reserving after the first read has exactly one effect', t => {
  const dir = freshDir(t);
  const winner = fixture('received', fileStore(dir, { initialize: true }));
  const adapter = offlineAdapter();
  const stale = createDelivery({ adapter, store: fileStore(dir), epoch: 1, clock() {
    winner.send(); // deterministic interleaving between the other read and exclusive create
    return 1000;
  } });
  const dispatch = () => stale.dispatch(sample, approve(sample));
  assert.throws(dispatch, { message: 'offline_store_unavailable' });
  assert.equal(dispatch().status, 'received');
  assert.equal(adapter.dispatches, 0);
  assert.equal(winner.adapter.dispatches, 1);
});
