"""RL05 independent verification, using only GET on the host.

python -I -B checks/rolling_window.py --home LIVE --project REPO --first BATCH1
--approvals DELIVERY1.json --root NEW_BATCH --manifest SCOPE2.json
[--watch SECONDS --pins PRIVATE.json --recheck-first]

SCOPE2 follows rolling_collect, with only jobs.window. Inspect the first batch,
then pin {"first_sha256":"..."} outside both batches to allow one optional
regression during observed work. After independent review inspect the retained
source and add "operation" (review number) and "window" (source SHA256) to the
pin to compile. Use private, isolated directories and atomic pin replacements.
Exit 0 is a tool pass only. Sample intersections describe host observations,
never CPU execution, target acceptance or authorization. Exit 3 means pending.
Only unit or boundary stages count toward observed_ms. Compile overlaps are
reported under builds. Replay older records with their original tool digests.
"""
import argparse
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rolling_collect as c
import rolling_delivery as d
from rolling_collect import need


def encode(obj):
    return json.dumps(obj, sort_keys=True).encode()


def sha(path):
    return d.digest(path.read_bytes())


TOOLS = (Path(__file__), Path(c.__file__), Path(d.__file__))
TOOL_DIGESTS = {p.name: sha(p) for p in TOOLS}


def ticket(state, spec):
    need(set(spec) == {'id', 'group', 'title', 'fingerprint'}
         and c.positive(spec['id']) and c.positive(spec['group']), 'ticket spec')
    job, = [j for j in state['items'] if j['id'] == spec['id']]
    need(job['group'] == spec['group'] and job['title'] == spec['title']
         and c.sha(job['title'] + '\n' + job['detail']) == spec['fingerprint'], 'ticket changed')
    return job


def replay(report, cwd, action):
    """Replay the whole probe plan, with no fallback to executing a missing stage."""
    d.check_clock(report)
    events = iter(report['stages'])
    cursor = report['start_ms']

    def read(_, directory, stage, command, expected=0, output=None, **kwargs):
        nonlocal cursor
        e = next(events, None)
        need(e and e['stage'] == stage and e['argv'] == list(map(str, command))
             and e['passed'] is True and e['code'] == expected == e['expected']
             and e['expected_stdout'] == output and (output is None or e['stdout'] == output)
             and cursor <= e['start_ms'] <= e['end_ms'] <= report['end_ms'], 'stage ' + stage)
        cursor = e['end_ms']
        return e['stdout']

    need(report['passed'] is True and not report.get('blocked')
         and report['start_ms'] < report['end_ms'], 'missing pass')
    rebuilt = dict(artifacts={})
    action(rebuilt, cwd, read)
    need(not list(events) and rebuilt['artifacts'] == report['artifacts']
         and rebuilt.get('observations') == report.get('observations'), 'changed report')


def first_batch(a, state, instance):
    """Read-only. Never create, complete or restart any first-batch run."""
    entries = d.load(a.approvals) if a.approvals.exists() else {}
    if set(entries) != set(d.KEYS):
        return
    d.validate(entries)
    store = a.first / 'delivery'
    ops = state['team']['command_center']['audit']['operations']
    pair = 'pair-' + '-'.join(str(entries[k]['operation']) for k in d.KEYS)
    if not (store / pair / 'result.json').is_file():
        return
    binding = d.load(a.first / 'inbox/binding.json')
    need(all(binding[k] == v for k, v in instance.items()), 'different first host')
    files, bins, reports, proofs = {}, {}, {}, {}

    def prior(name, approvals, action):
        folder = store / name
        report = d.load(folder / 'result.json')
        cwd = folder / report['directory']
        need(cwd.resolve().parent == folder.resolve() and cwd.resolve() == cwd
             and d.load(folder / 'approval.json') == approvals == report['approvals']
             and re.fullmatch('[a-f0-9]{64}', report['verifier_sha256'])
             and report['platform'] == sys.platform, 'different first approval')
        start = d.load(cwd / 'started.json')
        need(start == {k: report[k] for k in ('approvals', 'directory', 'start_ms',
                                              'verifier_sha256', 'platform')}
             | dict(stages=[], artifacts={}, passed=False), 'first start')
        replay(report, cwd, action)
        return report, cwd

    for key, entry in entries.items():
        name = str(entry['operation'])
        receipt = d.load(a.first / 'inbox' / (name + '.json'))
        spec = receipt['proof']['job']
        source, proof = c.extract(ticket(state, spec), ops, spec, binding['commit'])
        need(receipt['proof'] == proof and receipt['binding'] == binding
             and proof['approval'] == entry, 'first receipt')
        report, cwd = prior(name, {key: entry}, lambda r, p, run: d.verify(r, p, key, source, run))
        need((cwd / ('rolling_' + key + '.rs')).read_bytes() == source
             and (a.first / 'checks' / ('rolling_' + key + '.rs')).read_bytes() == source,
             'first source')
        bins[key] = cwd / 'cli.exe'
        files[key] = report['artifacts']['cli.exe']
        reports[key], proofs[key] = report, proof
    reports['pair'], _ = prior(pair, entries, lambda r, p, run: d.combine(r, p, bins, files, run))
    need(len({r['verifier_sha256'] for r in reports.values()}) == 1, 'mixed first verifier')
    samples = observations(a.first, proofs['coverage'], instance['pid'])
    pin = d.digest(encode([binding, proofs, reports, samples]))
    need(all(sha(path) == files[k] for k, path in bins.items()), 'first binary changed')
    return pin, bins, files, reports['overlap'], samples


def observations(root, proof, pid):
    work = proof['operations']['work']
    path = root / 'inbox' / f"work-{work['run']}.json"
    if not path.exists():
        return
    report = d.load(path)
    identity = dict(ticket=proof['job']['id'], group=proof['job']['group'],
                    attempt=proof['attempt'], operation=work['run'],
                    reserved_s=work['reserved_s'], launched_s=work['launched_s'],
                    started_sha256=work['started_sha256'])
    samples = report['samples']
    need(report['identity'] == identity and samples, 'sample identity')
    witness = dict(agent_id=f"R{work['run']}", fence=work['fence'], pid=pid,
                   started_sha256=work['started_sha256'], runner=True, liveness='fresh',
                   source='host', role='worker', activity='running', seat='held')
    last = ticks = revision = 0
    anchor = samples[0]['request_ms'] * 1_000_000 - samples[0]['request_monotonic_ns']
    for s in samples:
        need(all(s[k] == v and type(s[k]) is type(v) for k, v in witness.items())
             and all(type(s[k]) is int and 0 <= s[k] < 2**64
                     for k in ('request_ms', 'response_ms', 'revision',
                               'request_monotonic_ns', 'response_monotonic_ns'))
             and ticks <= s['request_monotonic_ns'] <= s['response_monotonic_ns']
             and all(abs(s[k + '_ms'] * 1_000_000 - s[k + '_monotonic_ns'] - anchor) <= 50_000_000
                     for k in ('request', 'response'))
             and last <= s['request_ms'] <= s['response_ms'] and revision <= s['revision']
             and work['launched_s'] * 1000 <= s['response_ms']
             and s['request_ms'] < (work['receipt_s'] + 1) * 1000, 'sample order')
        last, ticks, revision = s['response_ms'], s['response_monotonic_ns'], s['revision']
    left, right = samples[0]['response_ms'], samples[-1]['request_ms']
    if right > left:
        need((report['start_ms'], report['end_ms']) == (left, right), 'sample window')
        need(samples[-1]['request_monotonic_ns'] > samples[0]['response_monotonic_ns'],
             'bad monotonic window')
    else:
        need('start_ms' not in report and 'end_ms' not in report, 'invented window')
    return report


def work_for_recheck(job, ops, final, run):
    """Recover the observed work receipt without substituting a revision's times."""
    if run == final['work']:
        return final
    starts = [r for r in ops if r['run'] == run and r['event'] == 'reserved']
    need(c.positive(run) and run < final['work'] and len(starts) == 1, 'unknown recheck run')
    attempt = starts[0]['attempt']
    prior = [p for p in job['prior'] if p['attempt'] == attempt]
    need(c.positive(attempt) and attempt < final['attempt'] and len(prior) == 1, 'prior attempt')
    old = prior[0]
    work = c.receipt(dict(job, attempt=attempt), ops, 'work', old['candidate'], old['author'])
    returns = [r for r in ops if r['job'] == job['id'] and r['group'] == job['group']
               and r['attempt'] == attempt and r['phase'] == 'review' and r['event'] == 'receipt']
    verdict, _, reason = old['review'].partition('\n')
    need(work['run'] == run and len(returns) == 1 and verdict.strip() == 'RETURN'
         and reason.strip() and reason.strip() == old['reason']
         and work['last_id'] < returns[0]['id'] < final['operations']['work']['first_id']
         and returns[0]['facts']['valid'] is True and returns[0]['facts']['transport_ok'] is True
         and returns[0]['facts']['digest'] == c.sha(old['review'])
         and returns[0]['facts']['session_sha256'] == c.sha(old['reviewer'].lower())
         and returns[0]['facts']['next_state'] in ('queued', 'returned'), 'unverified prior RETURN')
    return dict(job=final['job'], work=run, attempt=attempt, operations=dict(work=work))


def once(folder, binding, action, guard, *, replay_only=False, progress=None):
    """A crash or a failed attempt never grants another execution."""
    start, result = folder / 'started.json', folder / 'result.json'
    guard()
    if not folder.exists():
        need(not replay_only, 'missing original execution')
        folder.mkdir()
        report = dict(binding=binding, start_ms=d.now(), start_monotonic_ns=time.monotonic_ns(),
                      stages=[], artifacts={}, passed=False)
        d.save(start, report)

        def run(*args, **kwargs):
            guard()
            value = d.execute(*args, **kwargs)
            if progress and len(report['stages']) in (3, 21):
                progress()
            return value

        try:
            action(report, folder, run)
            guard()
            report['passed'] = True
        except (OSError, ValueError, subprocess.TimeoutExpired, c.Blocked) as e:
            report['error'] = str(e)
        report.update(end_ms=d.now(), end_monotonic_ns=time.monotonic_ns())
        if report['passed']:
            try:
                replay(report, folder, action)
            except (OSError, ValueError, c.Blocked) as error:
                report.update(passed=False, error=str(error))
        c.retain(result, encode(report))
    need(start.is_file() and result.is_file(), 'unresolved ' + folder.name)
    report = d.load(result)
    need(report['binding'] == binding and d.load(start) == dict(
        binding=binding, start_ms=report['start_ms'], start_monotonic_ns=report['start_monotonic_ns'],
        stages=[], artifacts={}, passed=False),
        'changed ' + folder.name)
    replay(report, folder, action)
    guard()
    return report


BASE = '7 running 1 4 9 7 running 8 10 9'.split()


def cases():
    top = str(2**64 - 1)
    yield BASE, 0, '4 8'
    yield ['007', 'running', '0', '000', '0', '7', 'running', top, top, top], 0, '0 ' + top
    for changes, reason in [({5: '8'}, 'CHANGED'), ({5: '8', 6: 'done'}, 'CHANGED'),
                            ({1: 'queued', 2: '9'}, 'INACTIVE'),
                            ({6: 'unknown'}, 'INACTIVE'), ({6: 'done'}, 'INACTIVE'),
                            ({2: '5'}, 'ORDER'), ({8: '7'}, 'ORDER'), ({7: '3'}, 'ORDER'),
                            ({9: '8', 7: '4'}, 'ORDER'), ({7: '4'}, 'EMPTY')]:
        yield [changes.get(i, s) for i, s in enumerate(BASE)], 1, reason
    for args in ([], BASE[:-1], BASE + ['0']):
        yield args, 2, 'INVALID'
    for index, text in [(0, '0'), (5, '00'), (1, 'Running'), (6, ''), (2, '+1'), (3, '-1'),
                        (4, ''), (7, '８'), (8, '10 '), (9, str(2**64))]:
        args = BASE.copy()
        args[index] = text
        yield args, 2, 'INVALID'


def intersections(samples, report, *, explain=False):
    """Compute per-process evidence without running candidates or writing reports."""
    left, right = samples['start_ms'], samples['end_ms']
    first, last = samples['samples'][0], samples['samples'][-1]
    begin, end = first['response_monotonic_ns'], last['request_monotonic_ns']
    need(left == first['response_ms'] < last['request_ms'] == right and begin < end,
         'bad sample window')
    builds = {}
    tests = positive = 0
    winner = None
    zero_tests = []
    for i, event in enumerate(report['stages']):
        kind = event['stage']
        if kind not in ('unit', 'boundary', 'build-tests', 'build-cli'):
            continue
        x, y = event['start_ms'], event['end_ms']
        a, b = event['start_monotonic_ns'], event['end_monotonic_ns']
        need(x <= y and a <= b, 'reversed stage')
        need(abs((x - left) * 1_000_000 - (a - begin)) <= 50_000_000
             and abs((y - right) * 1_000_000 - (b - end)) <= 50_000_000,
             'different time bases')
        utc = max(0, min(right, y) - max(left, x))
        mono = max(0, min(end, b) - max(begin, a))
        hit = dict(stage_index=i, stage=kind, utc_ms=utc, monotonic_ns=mono,
                   observed_ms=min(utc, mono // 1_000_000))
        if kind in ('unit', 'boundary'):
            tests += 1
            positive += int(hit['observed_ms'] > 0)
            if explain is True and hit['observed_ms'] == 0:
                if hit['utc_ms'] == 0 and hit['monotonic_ns'] == 0:
                    reason = 'both_zero'
                elif hit['utc_ms'] == 0:
                    reason = 'utc_zero'
                elif hit['monotonic_ns'] == 0:
                    reason = 'monotonic_zero'
                else:
                    reason = 'sub_ms'
                zero_tests.append({'stage_index': i, 'stage': kind, 'reason': reason})
            # A very short test can fit in one coarse Windows clock tick.
            # Never feed a zero-length interval to the overlap executable.
            if x < y and a < b and (winner is None or hit['observed_ms'] > winner['observed_ms']):
                winner = hit
        else:
            need(kind not in builds, 'duplicate build stage')
            builds[kind] = hit
    result = dict(winner or dict(reason='no positive test stage', observed_ms=0),
                  builds=builds, test_stages=tests, positive_test_stages=positive)
    if explain is True:
        result['zero_tests'] = zero_tests
    return result


def measure(run, samples, report):
    if not samples or 'start_ms' not in samples:
        return dict(reason='no positive dual sample')
    if not report:
        return dict(reason='no first verification')
    result = intersections(samples, report)
    op = str(samples['identity']['operation'])
    result.update(work=op, sample_sha256=d.digest(encode(samples)),
                  report_sha256=d.digest(encode(report)))
    left, right = samples['start_ms'], samples['end_ms']
    first, last = samples['samples'][0], samples['samples'][-1]
    args = [v for s in (first, last)
            for v in (op, 'running', str(s['request_ms']), str(s['response_ms']), str(s['revision']))]
    window = run('window', args, 0, f'{left} {right}').split()
    if 'stage_index' not in result:
        return result
    event = report['stages'][result['stage_index']]
    utc, mono, ms = result['utc_ms'], result['monotonic_ns'], result['observed_ms']
    run('overlap', window + [str(event['start_ms']), str(event['end_ms'])], int(utc == 0), str(utc))
    clocks = (first['response_monotonic_ns'], last['request_monotonic_ns'],
              event['start_monotonic_ns'], event['end_monotonic_ns'])
    run('overlap', list(map(str, clocks)), int(mono == 0), str(mono))
    run('coverage', ['intersection', 'intersection' if ms else ''], int(ms == 0),
        'PASS' if ms else 'intersection')
    return result


def verify(report, cwd, execute, source, files, bins, pairs):
    path = cwd / 'rolling_window.rs'
    compiler = shutil.which('rustc')
    need(compiler and path.read_bytes() == source, 'compiler or source')
    execute(report, cwd, 'compiler', [compiler, '-vV'])
    for unit in (True, False):
        exe = cwd / ('unit.exe' if unit else 'cli.exe')
        flags = ['--test'] if unit else []
        need(path.read_bytes() == source, 'source changed')
        execute(report, cwd, 'build-tests' if unit else 'build-cli',
                [compiler, '--edition=2024', *flags, path, '-o', exe], timeout=120)
        report['artifacts'][exe.name] = sha(exe)
        if unit:
            result = execute(report, cwd, 'unit', [exe], timeout=60)
            need(re.search(r'test result: ok\. [1-9]\d* passed;', result), 'missing unit tests')
    report['artifacts'].update(files)

    def run(key, args, code, output):
        binary = exe if key == 'window' else bins[key]
        need(sha(binary) == report['artifacts']['cli.exe' if key == 'window' else key], 'binary')
        return execute(report, cwd, key, [binary, *args], code, output)

    for probe in cases():
        run('window', *probe)
    window = run('window', BASE, 0, '4 8').split()
    hits = []
    for label, start, code, expected in [('A', '6', 0, '2'), ('B', '8', 1, '0')]:
        if int(run('overlap', window + [start, '10'], code, expected)):
            hits.append(label)
    run('coverage', ['A,B', ','.join(hits)], 1, 'B')
    if int(run('overlap', window + ['7', '9'], 0, '1')):
        hits.append('B')
    run('coverage', ['A,B', ','.join(hits)], 0, 'PASS')
    report['observations'] = {name: measure(run, *pair) for name, pair in pairs.items()}


def poll(a, scope, state, interval, clocks):
    ops = state['team']['command_center']['audit']
    instance = dict(root=state['root'], pid=state['pid'], runtime=state.get('runtime'),
                    epoch=scope['epoch'], build=scope['build'], database_baseline=scope['baseline'])
    need(ops['ok'] is True and state['team']['gateway']['epoch'] == scope['epoch']
         and all(state.get(k) == scope[k] for k in ('pid', 'runtime', 'baseline', 'build')
                 if k in scope) and scope['build'] and scope['baseline'] and scope['epoch']
         and re.fullmatch('[a-f0-9]{40}', scope['commit']) and set(scope['jobs']) == {'window'},
         'scope or audit mismatch')
    spec = scope['jobs']['window']
    job = ticket(state, spec)
    inbox = a.root / 'inbox'
    fingerprint = dict(instance=instance, manifest_sha256=d.digest(encode(scope)))
    c.retain(inbox / 'binding.json', encode(fingerprint))
    c.observe(job, ops['operations'], inbox, interval, state['revision'], state=state, clocks=clocks)
    first = first_batch(a, state, instance)
    if not first:
        return 3
    pin, bins, files, prior, samples = first
    need(all(spec['id'] != row['ticket'] for row in d.load(a.approvals).values()), 'same ticket')
    if not (inbox / 'first.json').exists():
        print(json.dumps(dict(first_sha256=pin)), flush=True)
    c.retain(inbox / 'first.json', encode(dict(first_sha256=pin, artifacts=files)))
    pins = d.load(a.pins) if a.pins and a.pins.exists() else {}
    need(isinstance(pins, dict) and (not pins or (pins.get('first_sha256') == pin
         and set(pins) in ({'first_sha256'}, {'first_sha256', 'operation', 'window'}))), 'first pin')
    fingerprint.update(first_sha256=pin, tools=TOOL_DIGESTS)
    folder = a.root / 'recheck'
    first_approval = sha(a.approvals)

    def guard():
        need(d.load(a.manifest) == scope and d.load(a.pins) == pins
             and first_approval == sha(a.approvals)
             and all(sha(path) == files[k] for k, path in bins.items())
             and TOOL_DIGESTS == {p.name: sha(p) for p in TOOLS},
             'approval, tool or artifact changed')

    def protect(report, cwd, run):
        report['artifacts'] = files
        for key in d.KEYS:
            for args, code, output in d.cases(key):
                run(report, cwd, 'boundary', [bins[key], *args], code, output)

    def sample_progress():
        before, ticks = d.now(), time.monotonic_ns()
        try:
            fresh = c.snapshot(a.home, a.project)
        except (OSError, HTTPException):
            return
        end, tick_end = d.now(), time.monotonic_ns()
        live = ticket(fresh, spec)
        audit = fresh['team']['command_center']['audit']
        need(audit['ok'] is True and fresh['team']['gateway']['epoch'] == instance['epoch']
             and all(fresh.get(k) == state.get(k) for k in ('root', 'pid', 'runtime', 'build', 'baseline')),
             'different host during recheck')
        if live['run'] == job['run'] and live['attempt'] == job['attempt']:
            c.observe(live, audit['operations'], inbox, (before, end), fresh['revision'],
                      state=fresh, clocks=(ticks, tick_end))

    if job['state'] not in ('acceptance', 'done'):
        current = inbox / f"work-{job['run']}.json"
        if (a.recheck_first and pins == dict(first_sha256=pin)
                and job['state'] == 'running' and job['phase'] == 'work'
                and current.is_file() and not folder.exists()
                and d.load(current)['samples'][-1]['request_monotonic_ns'] == clocks[0]):
            c.launch(job, ops['operations'], 'work', job['run'])
            once(folder, dict(fingerprint, work=job['run']), protect, guard, progress=sample_progress)
            print('completed first protection', job['run'], flush=True)
        return 3

    source, proof = c.extract(job, ops['operations'], spec, scope['commit'])
    approval = proof['approval']
    need(proof['work'] > max(r['operation'] for r in d.load(a.approvals).values()),
         'not a subsequent batch')
    src = a.root / 'checks/rolling_window.rs'
    expected = dict(first_sha256=pin, window=d.digest(source), operation=approval['operation'])
    if not src.exists():
        print(json.dumps(expected), flush=True)
    c.retain(src, source)
    c.retain(inbox / 'window.json', encode(proof))
    if not pins or set(pins) == {'first_sha256'}:
        return 3
    need(pins == expected and c.positive(pins['operation']), 'window pin')
    timing, check = proof, None
    if folder.exists():
        run = d.load(folder / 'started.json')['binding']['work']
        need(run > max(r['operation'] for r in d.load(a.approvals).values()), 'earlier recheck')
        timing = work_for_recheck(job, ops['operations'], proof, run)
        check = once(folder, dict(fingerprint, work=run), protect, guard, replay_only=True)
    observed = observations(a.root, timing, instance['pid'])
    pairs = dict(first=(samples, prior), cross_batch=(observed, check))
    fingerprint.update(proof=proof, measured_work=timing['operations']['work'],
                       observations_sha256=d.digest(encode([observed, check])))

    def action(report, cwd, run):
        need(src.read_bytes() == source and d.load(inbox / 'window.json') == proof
             and observed == observations(a.root, timing, instance['pid'])
             and first_batch(a, state, instance) == first, 'window or first changed')
        target = cwd / src.name
        if not target.exists():
            need(not (cwd / 'result.json').exists(), 'staged source lost')
            c.retain(target, source)
        verify(report, cwd, run, source, files, bins, pairs)

    result = once(a.root / 'verification', fingerprint, action, guard)
    print(json.dumps(result['observations']), flush=True)
    return 0


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for key in ('home', 'project', 'manifest', 'root', 'first', 'approvals', 'pins'):
        cli.add_argument('--' + key, required=key != 'pins', type=lambda x: Path(x).resolve())
    cli.add_argument('--watch', type=int, default=0)
    cli.add_argument('--recheck-first', action='store_true')
    a = cli.parse_args()
    paths = [a.root, a.first, a.manifest, a.approvals] + ([a.pins] if a.pins else [])
    need(a.watch >= 0 and (not a.recheck_first or a.pins)
         and all(not any(p.is_relative_to(r) or r.is_relative_to(p) for r in (a.home, a.project))
                 and not any((parent / '.git').exists() for parent in [p, *p.parents])
                 and all(not p.is_relative_to(other) and not other.is_relative_to(p)
                         for other in paths[i+1:]) for i, p in enumerate(paths)), 'private paths')
    for name in ('inbox', 'checks', 'verification', 'recheck'):
        path = a.root / name
        need(path.resolve() == path, 'unsafe path')
        if name in ('inbox', 'checks'):
            path.mkdir(parents=True, exist_ok=True)
    scope = d.load(a.manifest)
    deadline = time.monotonic() + a.watch
    with (a.root / 'writer.lock').open('a+b') as lock:
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        while True:
            need(d.load(a.manifest) == scope, 'manifest changed')
            before, ticks = d.now(), time.monotonic_ns()
            state = c.snapshot(a.home, a.project)
            status = poll(a, scope, state, (before, d.now()), (ticks, time.monotonic_ns()))
            if status != 3 or time.monotonic() >= deadline:
                return status
            time.sleep(1)


if __name__ == '__main__':
    try:
        sys.exit(main())
    except c.Blocked as error:
        print('blocked:', error, file=sys.stderr)
        sys.exit(2)
    except (OSError, HTTPException, ValueError, TypeError, KeyError, AttributeError):
        print('blocked: invalid local input or snapshot', file=sys.stderr)
        sys.exit(2)
