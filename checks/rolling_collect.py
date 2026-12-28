"""Read-only selfhost collector. Use python -I -B checks/rolling_collect.py
--home LIVE --project REPO --root NEW_BATCH --manifest SCOPE.json [--watch SECONDS]
[--pins REVIEWED.json --approvals DELIVERY.json]. Keep all JSON outside the batch
and repository. SCOPE keys: build, baseline (database), commit (tested source),
epoch, optional pid/runtime, jobs {overlap,coverage}, each with id, group, title
and fingerprint SHA256(title + LF + detail). REVIEWED is a private, atomically
updated map of key to exact reviewed file SHA256. Pins issue one-way local
approvals. To revoke, stop the collector and withdraw DELIVERY.json directly.
Use a fresh private batch and control files for revisions.
"""
import argparse
from http.client import HTTPConnection, HTTPException
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rolling_delivery import KEYS, digest, load, now, save, unique, validate


class Blocked(Exception):
    pass


def need(condition, message):
    if not condition:
        raise Blocked(message)


def sha(text):
    return digest(text.encode())


def snapshot(home, project):
    cfg = load(home / 'config.json')
    need(cfg['format'] == 1 and cfg['mode'] == 'selfhost' and cfg['port'] == 17836
         and Path(cfg['root']).resolve(strict=True) == project
         and re.fullmatch('[a-f0-9]{64}', cfg['access']), 'config mismatch')
    conn = HTTPConnection('127.0.0.1', 17836, timeout=45)
    try:
        conn.request('GET', '/api/status', headers={
            'Origin': 'http://127.0.0.1:17836', 'X-Workflow-Access': cfg['access'],
            'Content-Type': 'application/json', 'Content-Length': '0', 'Connection': 'close'})
        response = conn.getresponse()
        need(response.status == 200, 'status unavailable')
        data = response.read(33554433)
        need(len(data) <= 33554432, 'oversized snapshot')
        state = json.loads(data, object_pairs_hook=unique)
    finally:
        conn.close()
    need(state['root'] == cfg['root'] and state['mode'] == 'selfhost'
         and state['project'] == 'workflow-35', 'wrong project')
    return state


def code(candidate):
    fences = list(re.finditer(r'(?m)^[ \t]*(?:```|~~~).*$', candidate))
    labels = [match[0].strip() for match in fences]
    # Allow only a single trailing verification example. Never extract its text.
    examples = {'```powershell', '```sh', '```bash', '```shell', '```console'}
    need(labels[:2] == ['```rust', '```'] and
         (len(labels) == 2 or
          (len(labels) == 4 and labels[2] in examples and labels[3] == '```')),
         'ambiguous Rust fence')
    body = candidate[fences[0].end() + 1:fences[1].start()]
    need(body.strip() and '\x00' not in body, 'empty Rust fence')
    return body.encode()


def positive(n):
    return type(n) is int and n > 0


def launch(job, ops, phase, run):
    rows = [r for r in ops if r['run'] == run and r['event'] in ('reserved', 'launched')]
    need(positive(run) and [r['event'] for r in rows] == ['reserved', 'launched']
         and all(r['phase'] == phase and all(r[k] == job[j] for k, j in
                 [('job', 'id'), ('group', 'group'), ('attempt', 'attempt')]) for r in rows),
         phase + ' launch mismatch')
    start, launched = rows
    need(positive(start['permit']) and launched['permit'] == start['permit']
         and launched['facts']['wrapper'] is True
         and re.fullmatch('[a-f0-9]{64}', launched['facts']['started_sha256'])
         and start['id'] < launched['id'] and start['time'] <= launched['time'],
         phase + ' invalid launch')
    return start, launched


def observe(job, ops, inbox, interval, revision, state=None, clocks=None):
    """A missing observation can never prevent receipt of an independent candidate."""
    if not interval or state is None or not clocks:
        return
    try:
        _observe(job, ops, inbox, interval, revision, state, clocks)
    except (Blocked, KeyError, TypeError, AttributeError, ValueError, OSError):
        return


def _observe(job, ops, inbox, interval, revision, state, clocks):
    run = job['run']
    if job['phase'] != 'work' or job['state'] != 'running':
        return
    rows = [r for r in ops if r['run'] == run]
    if not any(r['event'] == 'launched' for r in rows):
        return
    start, launched = launch(job, rows, 'work', run)
    need(rows[-1] == launched and not any(r['event'] == 'receipt' for r in rows), 'already received')
    agents, seat = state['agents'], state['executor_seat']
    matches = [a for a in agents['rows'] if a['id'] == f'R{run}'
               or (a['source'] == 'host' and a['run'] == run)]
    need(agents['ok'] is True and len(matches) == 1, 'no unique host runner')
    agent = matches[0]
    fence = start['facts']['fence']
    need(agent['source'] == 'host' and agent['id'] == f'R{run}' and agent['run'] == run
         and agent['job'] == job['id'] and agent['role'] == 'worker'
         and agent['activity'] == 'running' and agent['liveness'] == 'fresh'
         and agent['runner'] is True and seat['state'] == 'held' and seat['run'] == run
         and positive(fence) and seat['fence'] == fence and positive(state['pid']), 'not running')
    path = inbox / f'work-{run}.json'
    identity = dict(ticket=job['id'], group=job['group'], attempt=job['attempt'], operation=run,
                    reserved_s=start['time'], launched_s=launched['time'],
                    started_sha256=launched['facts']['started_sha256'])
    report = load(path) if path.exists() else dict(identity=identity, samples=[])
    samples = report['samples']
    before, after = interval
    begin, end = clocks
    witness = dict(agent_id=agent['id'], fence=fence, pid=state['pid'],
                   started_sha256=identity['started_sha256'], runner=True, liveness='fresh',
                   source='host', role='worker', activity='running', seat='held')
    anchor = samples[0] if samples else dict(request_ms=before, request_monotonic_ns=begin)
    drift = lambda ms, ns: abs((ms-anchor['request_ms'])*1_000_000 - (ns-anchor['request_monotonic_ns']))
    need(0 < begin <= end and drift(before, begin) <= 50_000_000
         and drift(after, end) <= 50_000_000
         and (not samples or samples[-1]['response_monotonic_ns'] <= begin)
         and all(all(s[k] == v for k, v in witness.items()) for s in samples), 'clock mismatch')
    need(report['identity'] == identity and before <= after and launched['time']*1000 <= after
         and (not samples or (samples[-1]['response_ms'] <= before
                              and samples[-1]['revision'] <= revision)), 'running clock conflict')
    samples.append(dict(request_ms=before, response_ms=after, revision=revision,
                        request_monotonic_ns=begin, response_monotonic_ns=end, **witness))
    first = samples[0]['response_ms']
    if before > first:
        report.update(start_ms=first, end_ms=before)
    save(path, report)


def receipt(job, ops, phase, text, identity):
    rows = [r for r in ops if r['job'] == job['id'] and r['phase'] == phase
            and r['attempt'] == job['attempt']]
    valid = [r for r in rows if r['event'] == 'receipt' and r['facts']['valid'] is True]
    need(len(valid) == 1, 'missing or ambiguous ' + phase + ' receipt')
    row = valid[0]
    run = row['run']
    for prior in {r['run'] for r in rows} - {run}:
        failed = [r for r in rows if r['run'] == prior and r['event'] == 'receipt']
        need(prior < run and len(failed) == 1 and failed[0]['facts']['valid'] is False
             and failed[0]['id'] < row['id'], 'unsettled prior ' + phase)
    start, launched = launch(job, ops, phase, run)
    origin, facts = start['facts'], row['facts']
    binding = job['binding']
    sid = sha(identity.lower())
    need(row['group'] == job['group'] and row['permit'] == start['permit']
         and sum(r['event'] == 'receipt' and r['run'] == run for r in ops) == 1
         and row['id'] > launched['id'] and row['time'] >= launched['time']
         and facts['transport_ok'] is True and facts['digest'] == sha(text)
         and facts['session_sha256'] == sid
         and facts['binding'] == (None if phase == 'work' else binding)
         and origin['binding'] == (binding if phase == 'review' else None)
         and origin['session_sha256'] == (sid if phase == 'review' else None)
         and facts['next_state'] == ('acceptance' if phase == 'review' else 'queued')
         and facts['started_sha256'] == launched['facts']['started_sha256']
         and positive(facts['fence']) and facts['fence'] == origin['fence']
         and facts['epoch'] == origin['epoch'] and facts['epoch']
         and facts['input_sha256'] == origin['input_sha256']
         and re.fullmatch('[a-f0-9]{64}', facts['input_sha256'])
         and re.fullmatch('[a-f0-9]{64}', facts['result_sha256']), phase + ' mismatch')
    return dict(run=run, reserved_s=start['time'], launched_s=launched['time'],
                receipt_s=row['time'], first_id=start['id'], last_id=row['id'],
                result_sha256=facts['result_sha256'], started_sha256=facts['started_sha256'],
                fence=facts['fence'],
                chain_sha256=sha(json.dumps([start, launched, row], sort_keys=True)))


def extract(job, ops, spec, commit):
    status, _, note = job['review'].partition('\n')
    for field in ('author', 'reviewer'):
        sid = job[field]
        need(isinstance(sid, str) and re.fullmatch(
            r'[a-fA-F0-9]{8}(?:-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}', sid)
            and int(sid.replace('-', ''), 16), 'invalid session')
    need(job['phase'] == 'review' and status.strip() == 'PASS' and note.strip()
         and job['author'] and job['reviewer'] and job['binding']
         and job['author'].lower() != job['reviewer'].lower(), 'no independent PASS')
    work = receipt(job, ops, 'work', job['candidate'], job['author'])
    check = receipt(job, ops, 'check', 'CLEAN', job['reviewer'])
    review = receipt(job, ops, 'review', job['review'], job['reviewer'])
    binding = job['binding']
    # engine::seal binds the entire original maker response, before fence extraction.
    sealed = sha(f"office/{job['id']}/{work['run']}/candidate\n{job['candidate']}")
    need(work['run'] < check['run'] < review['run'] == job['run']
         and work['last_id'] < check['first_id'] and check['last_id'] < review['first_id']
         and work['receipt_s'] <= check['reserved_s'] and check['receipt_s'] <= review['reserved_s']
         and binding['reviewer'] == check['run'] + 1000 == binding['context']
         and binding['task'] == job['task'] and binding['seat'] == 'Blind'
         and positive(binding['branch']) and positive(binding['revision'])
         and binding['digest'] == list(bytes.fromhex(sealed))
         and all(type(v) is int and 0 <= v <= 255 for v in binding['digest']), 'binding mismatch')
    body = code(job['candidate'])
    approval = dict(ticket=spec['id'], operation=review['run'], baseline=commit,
                    review='PASS', sha256=digest(body), receipt_sha256=review['result_sha256'])
    return body, dict(job=spec, attempt=job['attempt'], work=work['run'],
                      work_receipt_sha256=work['result_sha256'], check=check['run'],
                      operations=dict(work=work, check=check, review=review),
                      candidate_sha256=sha(job['candidate']), review_sha256=sha(job['review']),
                      approval=approval)


def retain(path, data):
    if not path.exists():
        with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        try:
            if os.name == 'nt':
                os.rename(f.name, path)  # Windows refuses replacement.
            else:
                os.link(f.name, path)
        finally:
            Path(f.name).unlink(missing_ok=True)
    need(not path.is_symlink() and path.read_bytes() == data, 'existing batch conflict')


def collect(state, scope, root, pins=None, approvals=None, interval=None, clocks=None):
    inbox = root / 'inbox'
    jobs = scope['jobs']
    audit = state['team']['command_center']['audit']
    need(audit['ok'] is True and scope['epoch'] and scope['epoch'] == state['team']['gateway']['epoch']
         and all(state[k] == scope[k] for k in ('build', 'baseline', 'pid', 'runtime')
                 if k in scope) and scope['build'] and scope['baseline']
         and re.fullmatch('[a-f0-9]{40}', scope['commit']), 'audit or instance mismatch')
    need(set(jobs) == set(KEYS) and len({j['id'] for j in jobs.values()}) == 2,
         'expected two distinct tickets')
    binding = dict(root=state['root'], pid=state['pid'], runtime=state.get('runtime'),
                   epoch=scope['epoch'], build=scope['build'], database_baseline=scope['baseline'],
                   commit=scope['commit'], manifest_sha256=sha(json.dumps(scope, sort_keys=True)))
    retain(inbox / 'binding.json', json.dumps(binding, sort_keys=True).encode())
    status, ready = {}, {}
    for key, spec in jobs.items():
        need(set(spec) == {'id', 'group', 'title', 'fingerprint'}
             and all(type(spec[k]) is int and spec[k] > 0 for k in ('id', 'group')), 'invalid ticket')
        matching = [item for item in state['items'] if item['id'] == spec['id']]
        need(len(matching) == 1, 'ticket mismatch')
        job = matching[0]
        need(job['group'] == spec['group'] and job['title'] == spec['title']
             and sha(job['title'] + '\n' + job['detail']) == spec['fingerprint'], 'scope mismatch')
        need(re.fullmatch('[a-z_]{1,32}', job['state']), 'invalid state')
        status[key] = dict(ticket=job['id'], state=job['state'], reason='waiting for independent PASS')
        observe(job, audit['operations'], inbox, interval, state['revision'], state, clocks)
        if job['state'] not in ('acceptance', 'done'):
            continue
        try:
            data, proof = extract(job, audit['operations'], spec, scope['commit'])
        except Blocked as e:
            status[key]['reason'] = str(e)
            continue
        row = proof['approval']
        path = inbox / (str(row['operation']) + '.json')
        source = root / 'checks' / ('rolling_' + key + '.rs')
        if not path.exists():
            need(not source.exists(), 'untracked or superseded input')
            retain(path, json.dumps(dict(received_ms=now(), revision=state['revision'],
                                         binding=binding, proof=proof)).encode())
        record = load(path)
        need(record['proof'] == proof and record['binding'] == binding, 'receipt conflict')
        retain(source, data)
        ready[key] = row
        status[key].update(operation=row['operation'], received_ms=record['received_ms'],
                           sha256=row['sha256'], reason='awaiting manual file pin')
    if pins:
        approved = load(pins) if pins.exists() else {}
        need(isinstance(approved, dict) and approved.keys() <= ready.keys()
             and all(ready[k]['sha256'] == v for k, v in approved.items()), 'pin mismatch')
        granted = {k: ready[k] for k in approved}
        if granted:
            validate(granted)
        old = load(approvals) if approvals.exists() else {}
        need(all(granted.get(k) == v for k, v in old.items()), 'approval conflict or withdrawal')
        if granted != old:
            need(load(pins) == approved, 'pins changed')
            save(approvals, granted)
        for k in granted:
            status[k]['reason'] = 'prepared'
    else:
        granted = ready
    last = inbox / 'status.json'
    if not last.exists() or load(last).get('jobs') != status:
        save(last, dict(observed_ms=now(), revision=state['revision'], jobs=status))
        print(json.dumps(status), flush=True)
    return len(granted) == len(KEYS)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for k in ('home', 'project', 'root', 'manifest', 'pins', 'approvals'):
        cli.add_argument('--' + k, type=Path, required=k not in ('pins', 'approvals'))
    cli.add_argument('--watch', type=int, default=0)
    args = cli.parse_args()
    home, project, root = (p.resolve() for p in (args.home, args.project, args.root))
    need(bool(args.pins) == bool(args.approvals), 'pins and approvals must be paired')
    paths = [p.resolve() for p in (args.manifest, args.pins, args.approvals) if p]
    need(len(set(paths)) == len(paths) and all(not p.is_relative_to(root) for p in paths)
         and not project.is_relative_to(root) and not home.is_relative_to(root)
         and all(not p.is_relative_to(home) and not p.is_relative_to(project)
                 and not any((a / '.git').exists() for a in p.parents) for p in paths + [root]),
         'use separate private batch and control paths')
    for name in ('checks', 'inbox'):
        folder = root / name
        need(folder.resolve() == folder and not (root / '.git').exists(), 'unsafe batch')
        folder.mkdir(parents=True, exist_ok=True)
    with (root / 'inbox' / 'collector.lock').open('a+b') as lock:
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return watch(args, home, project, root)


def watch(args, home, project, root):
    scope = load(args.manifest)
    end = time.monotonic() + args.watch
    while True:
        need(load(args.manifest) == scope, 'manifest changed')
        before, begin = now(), time.monotonic_ns()
        state = snapshot(home, project)
        if collect(state, scope, root, args.pins, args.approvals, (before, now()),
                   (begin, time.monotonic_ns())):
            return 0
        if time.monotonic() >= end:
            return 3
        time.sleep(1)


if __name__ == '__main__':
    try:
        sys.exit(main())
    except Blocked as e:
        print('blocked:', e, file=sys.stderr)
        sys.exit(2)
    except (OSError, HTTPException, ValueError, TypeError, KeyError, AttributeError):
        print('blocked: invalid local input or snapshot', file=sys.stderr)
        sys.exit(2)
