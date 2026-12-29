"""Exercise the resident controller on disposable loopback hosts with synthetic workers."""
from hashlib import sha256
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from coord_pilot import write
from s7_native import MARKER, trial, calls, native


def last_poll(state, d, log):
    """Only emit lifecycle fields, never requests, free text or raw log lines."""
    def fields(row, *keys):
        return {key: row.get(key) for key in keys}

    summary = {}
    if state:
        team = state['team']
        summary.update(revision=state['revision'], audit=team['command_center']['audit']['ok'],
                       seat=state['executor_seat']['state'],
                       schedule=fields(state['scheduler'], 'state', 'item', 'run'),
                       jobs=[fields(j, 'id', 'state', 'attempt', 'run') for j in state['items']],
                       sprints=[fields(r, 'id', 'state', 'pending', 'cost_pending')
                                for r in team['sprint']['rows']])
    try:
        marker = json.loads((d / 'pending').read_bytes())
        summary['pending'] = fields(marker, 'area', 'op', 'expected')
    except FileNotFoundError:
        summary['pending'] = None
    except (OSError, ValueError):
        summary['pending'] = 'unreadable'
    for line in reversed(log.read_bytes().splitlines()):
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if isinstance(event, dict) and ('watch' in event or event.get('op')):
            summary['controller'] = fields(event, 'revision', 'area', 'op', 'watch')
            break
    return summary


def watch(p, binary, fn, prepare=None):
    (p.work / 'release-first').touch()
    d = p.work / 'observer'
    d.mkdir()
    s = p.status()
    assert s['mode'] == 'pilot' and p.port != 17836
    policy = {k: s[k] for k in ('mode', 'root', 'build', 'baseline')}
    policy.update(schema=1, id='pilot-resident', epoch=s['team']['gateway']['epoch'],
                  owner='pilot', zone='-05:00', deferred=[], batches=[], jobs=[], observations=[],
                  runtime_sha256='a' * 64, routine=dict(version=1, after=0, enabled=True,
                  until=int(time.time()) + 900, harness=True))
    if prepare:
        prepare(d, policy)
    manifest = d / 'policy.json'
    pin = write(manifest, policy)
    args = [binary, 'pilot', p.path, p.work / 'source', str(p.port), d, manifest, pin]
    log = d / 'supervision.log'
    with log.open('wb') as sink:
        guard = subprocess.Popen([*args, 'supervise'], stdout=sink, stderr=sink)

    state, stage = None, 'startup'

    def until(predicate, what, timeout=65):
        nonlocal state, stage
        stage = what
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            state = p.status()
            assert not state['issue'], f'host issue during {what}'
            if predicate(state):
                return state
            if guard.poll() is not None:
                raise RuntimeError(f'guard exited during {what}')
            time.sleep(.25)
        raise TimeoutError(what)

    try:
        fn(until, d, args, log, guard)
    except Exception:
        try:
            report = json.dumps(last_poll(state, d, log))
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            report = 'incomplete snapshot or journal'
        print('last poll:', stage, report, flush=True)
        raise
    finally:
        (d / 'STOP').touch()
        guard.wait(30)


def scenario(p, binary):
    def probe(until, d, args, log, guard):
        def workers():
            return [json.loads(line)['worker'] for line in log.read_text('utf8').splitlines()
                    if line.startswith('{') and '"worker":' in line]

        initial = until(lambda s: '"waiting"' in log.read_text('utf8'), 'idle')
        time.sleep(.7)
        assert initial['revision'] == p.status()['revision'] and not calls(p)
        p.action('new', title='S7-B1', detail='KM-R1/simple/1')
        time.sleep(.9)
        assert not calls(p)
        p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
        s = until(lambda s: s['items'][1]['state'] == 'done' and
                  s['team']['sprint']['rows'][-1]['state'] == 'closed', 'first batch')
        assert native(s)['deepseek_used'] == 1 and len(calls(p)) == 2
        # Recreate a crash after the ledger accepted the request but before
        # the coordinator recorded its acknowledgement. Never send it again.
        records = [(path, json.loads(path.read_bytes())) for path in d.glob('action-*.json')]
        for op in ('accept', 'activate'):
            record, = [path for path, row in records if row['op'] == op]
            record.rename(d / 'pending')
            until(lambda s: record.exists() and not (d / 'pending').exists(), 'receipt ' + op, 8)
            assert len(calls(p)) == 2 and p.status()['revision'] == s['revision']
        assert len(workers()) == 1 and guard.poll() is None
        duplicate = subprocess.run([*args, 'supervise'], capture_output=True, timeout=10)
        assert duplicate.returncode and len(workers()) == 1
        # Terminate only this Pilot's just-created idle worker, not its supervisor.
        pid = workers()[0]
        assert pid not in (guard.pid, os.getpid(), p.p.pid)
        os.kill(pid, signal.SIGTERM if os.name == 'nt' else signal.SIGKILL)
        until(lambda s: len(workers()) == 2, 'restart')
        assert workers()[0] != workers()[1] and len(calls(p)) == 2
        p.action('pause')
        p.action('new', title='S7-A2', detail='S7-A2', routine='complex')
        time.sleep(1.1)
        assert p.status()['paused'] and len(calls(p)) == 2
        p.action('resume')
        s = until(lambda s: s['items'][2]['state'] == 'done' and
                  s['team']['sprint']['rows'][-1]['state'] == 'closed', 'next batch')
        assert len(s['team']['sprint']['rows']) == 2
        assert native(s)['deepseek_used'] == 1 and len(calls(p)) == 5
        assert s['items'][0]['attempt'] == 0 and s['team']['command_center']['audit']['ok']
        (d / 'STOP').touch()
        guard.wait(15)
        p.action('new', title='S7-B1', detail='S7-B1', routine='simple')
        time.sleep(.9)
        assert p.status()['items'][-1]['attempt'] == 0 and len(workers()) == 2
        print('PASS: no idle writes, ordinary intake isolated, new arrivals, two Sprints, '
              'one paid operation, worker recovery, pause and STOP', flush=True)
    watch(p, binary, probe)



def local_wait(p, binary):
    from s77 import grant, need, pool, requires, send
    p.action('new', title='S7-B1', detail='S7-B1', routine='complex')
    first = p.status()['items'][0]
    digest = sha256(b'S7-B1\nS7-B1').hexdigest()

    def prepare(d, policy):
        policy['jobs'].append(dict(id=1, group=1, fingerprint=digest, complexity='complex',
             paid=False, accept='manual', text_only=True, brief=first['plan']['brief'],
             required=['S7-B1']))
        policy['batches'].append(dict(name='manual', goal='external check', jobs=[1]))

    def probe(until, d, args, log, guard):
        before = until(lambda s: s['items'][0]['state'] == 'acceptance', 'special handoff')
        orig = before['items'][0]
        assert len(calls(p)) == 3
        p.action('pause')
        p.action('new', title='S7-A2', detail='S7-A2', routine='complex')
        send(p, 'register', **pool('builder'))
        requires(p, 2, need('builder'))
        p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
        p.action('resume')
        s = until(lambda s: s['items'][2]['state'] == 'done', 'independent target', 35)
        assert s['items'][1]['attempt'] == 0 and native(s)['deepseek_used'] == 1
        grant(p, 'builder', [2])
        s = until(lambda s: s['items'][1]['state'] == 'done', 'resource resumed', 35)
        assert s['team']['sprint']['rows'][0]['state'] == 'active'
        assert s['team']['sprint']['rows'][0]['jobs'] == [1]
        assert all(s['items'][0][k] == orig[k] for k in
            ('state','run','attempt','review','candidate','author','reviewer','prior'))
        assert len(calls(p)) == 8 and native(s)['deepseek_used'] == 1
        assert s['team']['command_center']['audit']['ok']
        print('PASS: special acceptance untouched, resource wait, independent work, restored grant')
    watch(p, binary, probe, prepare)


def active_model_wait(p, binary):
    model_wait(p, binary, active=True)


def model_wait(p, binary, active=False):
    from s4b_web import request

    def prefer(value):
        version = p.status()['team']['resource_center']['models']['version']
        p.call('team', request(p, 'resource_center', 'model_layer', level='job', id=1,
                               version=version, layer=dict(prefer=value), reason='fixture restriction'))

    p.action('new', title='S7-B1', detail='S7-B1', routine='complex')
    if active:
        from s79_sprint import draft, step
        digest = sha256(b'S7-B1\nS7-B1').hexdigest()
        draft(p, [1], name=f'R1-1-{digest[:10]}', goal='日常单按原件完成独验和签收',
              owner='pilot', zone='-05:00', target=True)
        step(p, 'freeze')
        step(p, 'start')
        original, = p.status()['team']['sprint']['rows']
        assert original['state'] == 'active' and original['jobs'] == [1]
    prefer('deepseek')  # This explicit choice cannot satisfy a mandatory Astra role.
    p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
    p.action('new', title='S7-A1', detail='S7-A1 independent', routine='simple')

    def probe(until, d, args, log, guard):
        def settled(s, count):
            entries = s['team']['sprint']['rows']
            return (len(entries) == count and all(r['state'] == 'closed' for r in entries)
                    and not (d / 'pending').exists())

        if active:
            first = until(lambda s: all(j['state'] == 'done' for j in s['items'][1:])
                          and not (d / 'pending').exists(), 'independent paid jobs during Sprint')
            row, = first['team']['sprint']['rows']
            assert all(row[k] == original[k] for k in
                       ('id', 'version', 'owner', 'jobs', 'initial', 'state', 'pending'))
            assert not any(1 in grant['groups'] for grant in first['team']['command_center']['permits'])
        else:
            first = until(lambda s: settled(s, 2), 'two separate eligible paid jobs')
        assert [j['state'] for j in first['items']] == ['queued', 'done', 'done']
        assert first['items'][0]['attempt'] == first['items'][0]['run'] == 0
        assert native(first)['deepseek_used'] == 2 and len(calls(p)) == 4
        assert first['team']['resource_center']['models']['layers']['job:1']['prefer'] == 'deepseek'
        assert not any(a['group'] == 1 for a in first['team']['command_center']['answers'])
        prefer('auto')  # Only the controller removes the contradictory local preference.
        final = until(lambda s: settled(s, 1 if active else 3), 'original complex job after policy correction')
        assert all(j['state'] == 'done' and j['attempt'] == 1 for j in final['items'])
        assert native(final)['deepseek_used'] == 2 and len(calls(p)) == 7
        assert [r['jobs'] for r in final['team']['sprint']['rows']] == ([[1]] if active else [[2], [3], [1]])
        center = final['team']['command_center']
        permits = [v for v in center['permits'] if v['op'] == 'activate']
        assert [(p['groups'], p['models']['paid_calls']) for p in permits] == [
            ([2], 1), ([3], 1), ([1], 0)]
        assert center['audit']['ok']
        starts = [r for r in center['audit']['operations'] if r['event'] == 'reserved']
        astra = 'gpt-6.3-astra'
        assert [(r['job'], r['phase'], r['facts']['selection']['model']) for r in starts] == [
            (job, phase, 'deepseek-v4-pro' if job != 1 and phase == 'work' else astra)
            for job in (2, 3, 1) for phase in ('work', 'check', 'review')]
        print(f'PASS: incompatible job left untouched (active Sprint={active}), two separate paid first passes, '
              'original complex job recovered with Astra')
    watch(p, binary, probe)


def proof_wait(p, binary):
    p.action('new', title='S7-B1', detail='not authorized')
    p.action('new', title='S7-A2', detail='S7-A2')
    fp = sha256(b'S7-A2\nS7-A2').hexdigest()
    payload = b'regression ok'

    def prepare(d, policy):
        policy['deferred'].append(1)
        policy['observations'].append(dict(id=2, group=2, fingerprint=fp, needs='test log'))
        pin = write(d / 'proof-2.json', dict(job=2, fingerprint=fp, suite='isolation',
            passed=True, build=p.status()['build'], log_sha256=sha256(payload).hexdigest()))
        policy['routine']['verification'] = [dict(id=2, group=2, fingerprint=fp,
            brief='bound verification', paid=False, complexity='complex', required=['S7-A2'],
            accept='evidence', proof_sha256=pin, suite='isolation')]
        (d / 'proof-2.log').write_bytes(b'not the pinned log')

    def probe(until, d, args, log, guard):
        state = until(lambda s: '"waiting"' in log.read_text('utf8'), 'proof wait')
        time.sleep(.8)
        assert state['revision'] == p.status()['revision'] and not calls(p)
        (d / 'proof-2.log').write_bytes(payload)
        s = until(lambda s: s['items'][1]['state'] == 'done'
                  and s['team']['sprint']['rows'][0]['state'] == 'closed', 'proof arrival', 38)
        assert s['items'][0]['attempt'] == 0 and len(calls(p)) == 3
        print('PASS: changed proof rejected, original receipt unblocked, held scope preserved')
    watch(p, binary, probe, prepare)


def supplement(p, binary):
    from s712_escalation import REPORT, decide
    (p.work / 's712-enabled').touch()
    report = p.work / 's712-report'
    msg = 'BLOCKED\n' + json.dumps(dict(REPORT, kind='blocked'), ensure_ascii=False)
    report.write_text(json.dumps(msg), encoding='ascii')

    def prepare(d, policy):
        policy['routine']['supplemented_resume'] = True

    def probe(until, d, args, log, guard):
        p.action('new', title='S712-PARENT', detail='S712-PARENT', routine='complex')
        first = until(lambda s: s['items'][0]['state'] == 'blocked', 'genuine report')
        original = first['items'][0]['run']
        report.unlink()
        assert decide(p, 'supplement', '增加协议及固定样例')['state'] == 'open'
        time.sleep(1)
        assert len(calls(p)) == 1 and p.status()['items'][0]['run'] == original
        assert decide(p, 'resume', '按协议和样例继续核验原单')['state'] == 'closed'
        s = until(lambda s: s['items'][0]['state'] == 'done', 'unpaid resume', 30)
        assert s['items'][0]['attempt'] == 2 and native(s)['deepseek_used'] == 0
        assert s['team']['escalations']['cases'][0]['run'] == original
        assert [phase for _, phase, _ in calls(p)] == ['work', 'work', 'check', 'review']
        assert not s['team']['command_center']['permits'][-1].get('models')
        print('PASS: supplementation alone waits, one controller decision permits a single unpaid revision')
    watch(p, binary, probe, prepare)


def exhausted(p, binary):
    (p.path / 'cost-exhausted').touch()
    def probe(until, d, args, log, guard):
        p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
        first = until(lambda s: s['team']['resource_center']['models']['account_status'] ==
                      'exhausted', 'account exhaustion', 22)
        assert first['items'][0]['state'] == 'blocked' and native(first)['deepseek_used'] == 1
        p.action('new', title='S7-A2', detail='S7-A2', routine='simple')
        s = until(lambda s: s['items'][1]['state'] == 'done', 'independent fallback', 24)
        assert native(s)['deepseek_used'] == 1 and len(calls(p)) == 3
        assert s['items'][0]['run'] == first['items'][0]['run']
        print('PASS: terminal exhaustion closes paid lane only, no replay')
    watch(p, binary, probe)


def pending(p, binary):
    (p.path / 'cost-missing').touch()
    def probe(until, d, args, log, guard):
        def closed(s, count):
            # Acceptance precedes a separate versioned Sprint close. Injecting a
            # new ticket mid-close can leave an unconfirmed controller request.
            rows = s['team']['sprint']['rows']
            if (len(rows) != count or any(r['state'] != 'closed' for r in rows)
                    or (d / 'pending').exists()):
                return False
            assert [r['jobs'] for r in rows] == [[i + 1] for i in range(count)]
            records = (json.loads(f.read_bytes()) for f in d.glob('action-*.json'))
            return sum(r['area'] == 'sprint' and r['op'] == 'close' for r in records) == count

        p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
        s = until(lambda s: s['items'][0]['state'] == 'done' and closed(s, 1),
                  'lost paid reply: first job done and Sprint 1 close archived', 50)
        assert native(s)['deepseek_used'] == 1
        hold, = [op for op in s['team']['command_center']['audit']['operations']
                 if op['event'] == 'cost_pending']
        assert hold['job'] == 1 and hold['facts']['provider']['charge'] == 'pending'
        (p.path / 'cost-missing').unlink()
        p.action('new', title='S7-A1', detail='S7-A1 next ticket', routine='simple')
        s = until(lambda s: s['items'][1]['state'] == 'done' and closed(s, 2),
                  'next paid job done and Sprint 2 close archived', 32)
        assert native(s)['deepseek_used'] == 2 and len(calls(p)) == 5
        assert s['items'][0]['attempt'] == 2 and s['items'][1]['attempt'] == 1
        audit = s['team']['command_center']['audit']
        assert audit['ok'] and [op for op in audit['operations']
                                if op['event'] == 'cost_pending'] == [hold]
        assert [op['event'] for op in audit['operations'] if op['run'] == hold['run']] == [
            'reserved', 'launched', 'uncertain', 'cost_pending']
        assert [(r['cost_pending'], r['pending']) for r in s['team']['sprint']['rows']] == [
            (1, 0), (0, 0)]
        print('PASS: pending charge retained, then one distinct paid grant on next ticket')
    watch(p, binary, probe)

if __name__ == '__main__':
    exe, fixture, binary = [Path(f).resolve(strict=True) for f in sys.argv[1:4]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or exe == fixture:
        raise SystemExit('synthetic worker and assertions required')
    for case in [active_model_wait, model_wait, supplement, exhausted, pending, proof_wait, local_wait, scenario]:
        trial(exe, fixture, sha256(exe.read_bytes()).hexdigest(), lambda p: case(p, binary))
