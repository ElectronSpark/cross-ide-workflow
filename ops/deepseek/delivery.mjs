// #89 offline exercise. No model, network, process, credential or host access.
import { createHash } from 'node:crypto';
import { lstatSync, readdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { isAbsolute, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const sha = text => createHash('sha256').update(text).digest('hex');
const digest = value => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);
const id = value => typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/.test(value);
const positive = value => Number.isSafeInteger(value) && value > 0;
const ids = ['project', 'job', 'actor', 'reviewer', 'actorContext', 'reviewerContext', 'operation'];
const binding = [...ids, 'epoch', 'materialSha256'];
const pending = ['pending', 'disconnected', 'timeout', 'cancelled'];
const stores = new WeakMap();
const adapters = new WeakMap();

function requireThat(condition, code) {
  if (!condition) throw new Error(code);
}

function exact(value, fields) {
  return value !== null && typeof value === 'object' && Object.getPrototypeOf(value) === Object.prototype
    && Reflect.ownKeys(value).length === fields.length
    && fields.every(k => Object.hasOwn(value, k) && 'value' in Object.getOwnPropertyDescriptor(value, k));
}

function matches(row, value, ...extra) {
  return exact(value, [...binding, ...extra]) && binding.every(k => row[k] === value[k]);
}

export function bindingFor(request) {
  requireThat(exact(request, [...ids, 'epoch', 'material'])
    && ids.every(k => id(request[k])) && positive(request.epoch), 'invalid_request');
  const { actor, reviewer, actorContext, reviewerContext, material } = request;
  requireThat(actor.toLowerCase() !== reviewer.toLowerCase()
    && actorContext.toLowerCase() !== reviewerContext.toLowerCase(), 'independent_review_required');
  requireThat(typeof material === 'string' && material.length <= 16384 && material.trim()
    && material.isWellFormed() && !material.includes('\0')
    && Buffer.byteLength(material) <= 16384, 'invalid_material');
  return { ...Object.fromEntries(ids.map(k => [k, request[k]])), epoch: request.epoch, materialSha256: sha(material) };
}

// Only these in-process fixtures are usable. No callback/URL/executable is accepted.
export function offlineAdapter(mode = 'received') {
  requireThat(['received', 'pending', 'disconnected', 'timeout', 'quota'].includes(mode), 'offline_only');
  const replies = new Map();
  let count = 0;
  const handle = Object.freeze({
    get dispatches() { return count; },
    settle(operation, receipt) {
      requireThat(id(operation) && !replies.has(operation), 'invalid_fixture');
      replies.set(operation, structuredClone(receipt));
    },
  });
  adapters.set(handle, {
    send(key) {
      count++;
      if (mode === 'received') {
        handle.settle(key.operation, { ...key, candidateSha256: sha('offline:' + key.materialSha256) });
        return 'pending';
      }
      return mode;
    },
    query: operation => replies.get(operation),
  });
  return handle;
}

function storeHandle(read, append) {
  const handle = Object.freeze({});
  stores.set(handle, { read, append });
  return handle;
}

export function memoryStore() {
  const events = [];
  return storeHandle(() => structuredClone(events), (index, event) => {
    requireThat(events.length === index, 'revision_conflict');
    events.push(structuredClone(event));
  });
}

// Pass an existing private, empty directory outside the checkout, initialize only
// once. Each immutable event has a detached checksum. A competing writer loses
// exclusive create; an incomplete pair blocks reopening rather than freeing a job.
export function fileStore(dir, { initialize = false } = {}) {
  const repo = fileURLToPath(new URL('../../', import.meta.url));
  requireThat(typeof dir === 'string' && isAbsolute(dir)
    && (process.platform !== 'win32' || /^[a-zA-Z]:[\\/][^:]*$/.test(dir)), 'private_directory_required');
  const rel = relative(repo, dir);
  requireThat(isAbsolute(rel) || rel.startsWith('..' + sep), 'private_directory_required');
  const guard = action => {
    try {
      const stat = lstatSync(dir);
      requireThat(stat.isDirectory() && relative(realpathSync.native(dir), resolve(dir)) === ''
        && (process.platform === 'win32' || (stat.mode & 0o077) === 0), 'private_directory_required');
      return action();
    } catch {
      throw new Error('offline_store_unavailable');
    }
  };
  const name = i => 'dsh-' + String(i).padStart(10, '0');
  const append = (i, event) => guard(() => {
    const body = JSON.stringify([i, event]);
    const options = { flag: 'wx', mode: 0o600, flush: true };
    writeFileSync(join(dir, name(i) + '.json'), body, options);
    writeFileSync(join(dir, name(i) + '.sha256'), sha(body), options);
  });
  function readEntry(entry) {
    const path = join(dir, entry);
    const stat = lstatSync(path);
    requireThat(stat.isFile() && stat.nlink === 1 && stat.size <= 4096, 'invalid_entry');
    return readFileSync(path, 'utf8');
  }
  const read = () => guard(() => {
    const files = readdirSync(dir).sort();
    const events = [];
    for (let i = 0; i * 2 < files.length; i++) {
      const data = files[i * 2], check = files[i * 2 + 1];
      requireThat(data === name(i) + '.json' && check === name(i) + '.sha256', 'unexpected_entry');
      const body = readEntry(data);
      requireThat(sha(body) === readEntry(check), 'invalid_checksum');
      const [index, event] = JSON.parse(body);
      requireThat(index === i, 'invalid_sequence');
      events.push(event);
    }
    requireThat(events.shift() === 'dsh-offline-v1', 'wrong_store');
    return events;
  });
  if (initialize === true) {
    guard(() => requireThat(readdirSync(dir).length === 0, 'directory_in_use'));
    append(0, 'dsh-offline-v1');
  }
  read();
  return storeHandle(read, (index, event) => append(index + 1, event));
}

// Clock and expiresAt use Unix milliseconds. Approval covers one reservation
// and its receipt deadline. Cancellation is local; a late receipt is retained.
export function createDelivery({ adapter, store = memoryStore(), clock = Date.now, epoch }) {
  const channel = adapters.get(adapter);
  const log = stores.get(store);
  requireThat(channel && log && positive(epoch) && typeof clock === 'function', 'offline_only');
  const now = () => {
    const time = clock();
    requireThat(positive(time), 'invalid_clock');
    return time;
  };
  function load() {
    const events = log.read();
    const state = { revision: events.length, epoch: 0, disabled: false, jobs: new Map() };
    for (const event of events) {
      if (event.row) state.jobs.set(event.row.operation, event.row);
      else if (event.disabled === true) state.disabled = true;
      else if (positive(event.epoch) && event.epoch > state.epoch) state.epoch = event.epoch;
      else throw new Error('invalid_event');
    }
    requireThat(state.epoch <= epoch, 'stale_epoch');
    return state;
  }
  const initial = load();
  if (initial.epoch < epoch) log.append(initial.revision, { epoch });

  function current(state, operation) {
    requireThat(id(operation) && state.jobs.has(operation), 'unknown_operation');
    return state.jobs.get(operation);
  }
  function change(state, row, status, extra = {}, updatedAt = now()) {
    const updated = { ...row, status, updatedAt, ...extra };
    requireThat(updated.updatedAt >= row.updatedAt, 'clock_rollback');
    log.append(state.revision, { row: updated });
    return updated;
  }
  function reconcile(operation) {
    const state = load();
    const row = current(state, operation);
    if (!pending.includes(row.status)) return row;
    const reply = channel.query(operation);
    const time = now();
    const expired = time >= row.expiresAt || row.status === 'timeout';
    if (reply === undefined) {
      return expired && !['cancelled', 'timeout'].includes(row.status)
        ? change(state, row, 'timeout', {}, time) : row;
    }
    requireThat(matches(row, reply, 'candidateSha256') && digest(reply.candidateSha256), 'receipt_mismatch');
    const reason = row.status === 'cancelled' ? 'cancelled'
      : row.epoch !== epoch ? 'stale_epoch' : expired ? 'timeout' : null;
    return change(state, row, reason ? 'quarantined' : 'received',
      { candidateSha256: reply.candidateSha256, reason }, time);
  }
  function dispatch(request, approval) {
    const key = bindingFor(request);
    const state = load();
    const previous = state.jobs.get(key.operation);
    requireThat(matches(key, approval, 'approved', 'expiresAt') && approval.approved === true
      && positive(approval.expiresAt), 'approval_required');
    if (previous) {
      requireThat(binding.every(k => previous[k] === key[k])
        && approval.expiresAt === previous.expiresAt, 'operation_conflict');
      return previous;
    }
    requireThat(!state.disabled, 'disabled');
    requireThat(key.epoch === epoch, 'stale_epoch');
    requireThat(![...state.jobs.values()].some(r => r.project === key.project && r.job === key.job),
      'job_already_reserved');
    const time = now();
    requireThat(time < approval.expiresAt, 'approval_expired');
    const row = { ...key, approved: true, expiresAt: approval.expiresAt,
      status: 'pending', createdAt: time, updatedAt: time };
    log.append(state.revision, { row }); // Crash after this point: only reconcile the original operation.
    const result = channel.send(key);
    return result === 'pending' ? reconcile(key.operation)
      : change({ revision: state.revision + 1 }, row, result);
  }
  function cancel(operation) {
    const state = load();
    const row = current(state, operation);
    requireThat(pending.includes(row.status), 'already_resolved');
    return row.status === 'cancelled' ? row : change(state, row, 'cancelled');
  }
  function review(operation, proof) {
    const state = load();
    const row = current(state, operation);
    requireThat(row.epoch === epoch && ['received', 'reviewed', 'returned'].includes(row.status),
      'review_unavailable');
    requireThat(matches(row, proof, 'candidateSha256', 'clean', 'verdict', 'evidenceSha256')
      && proof.clean === true && proof.candidateSha256 === row.candidateSha256
      && digest(proof.evidenceSha256) && ['pass', 'fail'].includes(proof.verdict), 'review_mismatch');
    const status = proof.verdict === 'pass' ? 'reviewed' : 'returned';
    if (row.status === 'received') return change(state, row, status, { evidenceSha256: proof.evidenceSha256 });
    requireThat(row.status === status && row.evidenceSha256 === proof.evidenceSha256, 'review_conflict');
    return row;
  }
  function disable() {
    const state = load();
    if (!state.disabled) log.append(state.revision, { disabled: true });
  }
  return Object.freeze({ dispatch, lookup: operation => current(load(), operation), reconcile, cancel, review, disable });
}

export function runOfflineCheck() {
  const request = { project: 'demo', job: 'fixture', actor: 'a', reviewer: 'b', actorContext: 'one',
    reviewerContext: 'two', epoch: 1, operation: 'example', material: 'offline fixture' };
  const key = bindingFor(request);
  const approval = { ...key, approved: true, expiresAt: 2000 };
  const adapter = offlineAdapter();
  const service = createDelivery({ adapter, epoch: 1, clock: () => 1000 });
  const { candidateSha256 } = service.dispatch(request, approval);
  service.dispatch(request, approval);
  service.review(key.operation, { ...key, candidateSha256, clean: true,
    verdict: 'pass', evidenceSha256: sha('fixture review') });
  service.disable();
  const { status } = service.lookup(key.operation);
  requireThat(status === 'reviewed' && adapter.dispatches === 1, 'offline_check_failed');
  return { ok: true, simulated: true, dispatches: adapter.dispatches, status };
}
