"""Exercise the companion through the public loopback API and an isolated fixture."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, trial
from s79_sprint import orders, send_scope, step


def digest(data):
    return sha256(data).hexdigest()


def write(path, data):
    path.write_text(json.dumps(data), encoding='utf8')
    return digest(path.read_bytes())


def test(p, binary, correction=0, lost=False, manual=False):
    if lost:
        (p.path / 'cost-missing').touch()
    if correction or manual:
        (p.work / 'coord-return-once').touch()
    if correction == 2:
        (p.work / 'coord-return-twice').touch()
    orders(p, 'S7-B1', 'S7-A1', 'S7-A2')
    (p.work / 'release-first').touch()
    p.call('team', request(p, 'board', 'move', id=1, column='hold',
                           version=p.status()['items'][0]['plan']['version']))
    p.call('team', request(p, 'planning', 'order', version=0, groups=[1, 3, 2],
                           reason='initial pilot order'))
    send_scope(p, 'classify', jobs=[2, 3], line='backlog', approved=True, reason='pilot')
    s = p.status()
    policy = {k: s[k] for k in ('mode', 'root', 'build', 'baseline')}
    policy.update(schema=1, id='pilot-scope', epoch=s['team']['gateway']['epoch'],
                  owner='pilot coordinator', zone='-05:00', deferred=[1], batches=[], jobs=[],
                  runtime_sha256='a' * 64)
    d = p.work / 'coord'
    d.mkdir()
    manifest = d / 'scope.json'
    for j in s['items'][1:]:
        i = j['id']
        fp = digest((j['title'] + '\n' + j['detail']).encode())
        job = dict(id=i, group=j['group'], fingerprint=fp, complexity='simple', paid=i == 2,
                   allow_failover=lost and i == 2, repair_return=bool(correction), brief='synthetic original checklist', accept='text', text_only=True,
                   required=['candidate-' + j['title']])
        policy['jobs'].append(job)
        policy['batches'].append(dict(name=f'Pilot-{i}', goal='test recovery', jobs=[i]))
    log = d / 'proof-3.log'
    log.write_bytes(b'isolation OK')
    proof = dict(job=3, fingerprint=fp, suite='isolation', passed=True, build=s['build'],
                 log_sha256=digest(log.read_bytes()))
    job.update(accept='evidence', text_only=False, suite='isolation',
               proof_sha256=write(d / 'proof-3.json', proof))
    if manual:
        policy['jobs'][0].update(complexity='complex', paid=False, accept='manual')
    pin = write(manifest, policy)

    def invoke(verb='run', fail='', expected=pin):
        result = subprocess.run([binary, 'pilot', p.path, p.work / 'source', str(p.port),
                                 d, manifest, expected, verb], timeout=100, capture_output=True)
        print(result.stdout.decode(), result.stderr.decode(), flush=True)
        assert result.returncode == int(bool(fail))
        assert fail in result.stderr.decode()

    invoke(fail='digest changed', expected='0' * 64)
    for name in ['STOP', 'pending']:
        (d / name).touch()
        invoke(fail='blocked by ' + name)
        (d / name).unlink()
    log.write_bytes(b'wrong')
    invoke(fail='test log mismatch')
    log.write_bytes(b'isolation OK')
    invoke('preview')
    assert s['revision'] == p.status()['revision'] and not calls(p)
    invoke('once')
    assert p.status()['revision'] > s['revision']
    if manual:
        invoke(fail='job needs reconciliation')
        prior = p.status()
        old = prior['items'][1]
        assert old['state'] == 'returned' and len(calls(p)) == 3
        assert prior['team']['planning']['blocked']
        step(p, 'stop')
        assert p.status()['team']['planning']['blocked']
        step(p, 'close', backlog=[2], carry=[])
        plan = p.status()['team']['planning']
        print('archived', plan, flush=True)
        assert not plan['blocked'] and plan['groups'][0] == 2
        order = plan['groups']
        for groups in [[1, 2, 3], [3] + [k for k in reversed(order) if k != 3]]:
            p.call('team', request(p, 'planning', 'order', version=plan['version'],
                                   groups=groups, reason='invalid move'), want=409)
        policy['jobs'].pop(0)
        policy['batches'].pop(0)
        policy['observations'] = [dict(id=2, group=2, fingerprint=digest(
            (old['title'] + '\n' + old['detail']).encode()), needs='manual revision')]
        pin2 = write(manifest, policy)
        invoke(expected=pin2)
        final = p.status()
        assert final['items'][2]['state'] == 'done'
        assert final['items'][0]['plan'] == s['items'][0]['plan']
        assert all(final['items'][1][k] == old[k] for k in
                   ('state', 'attempt', 'candidate', 'prior', 'review', 'reviewer', 'run'))
        assert final['team']['command_center']['audit']['ok']
        assert final['executor_seat']['state'] == 'free'
        assert [phase for _, phase, _ in calls(p)] == ['work', 'check', 'review'] * 2
        invoke(expected=pin2)
        assert final['revision'] == p.status()['revision'] and len(calls(p)) == 6
        print('PASS: explicit hand-back preserved the return and allowed independent work')
        return
    invoke()
    final = p.status()
    print('states', [j['state'] for j in final['items']], final['scheduler']['state'],
          'sprints', [r['state'] for r in final['team']['sprint']['rows']])
    assert final['items'][0]['plan'] == s['items'][0]['plan']
    assert all(j['state'] == 'done' for j in final['items'][1:])
    rows = final['team']['sprint']['rows']
    assert len(rows) == 2 and all(r['state'] == 'closed' and r['target'] for r in rows)
    assert final['team']['command_center']['audit']['ok']
    invoke()
    assert final['revision'] == p.status()['revision']
    assert [phase for _, phase, _ in calls(p)] == (['work'] if lost else []) + ['check', 'review'] + ['work', 'check', 'review'] * (1 + int(correction))
    gate = final['team']['gateway']['codex']
    assert gate['deepseek_used'] == 1 and gate['codex_used'] == 5 + int(lost) + 3 * int(correction)
    audit = final['team']['command_center']['audit']['operations']
    assert len({op['run'] for op in audit if op['event'] == 'receipt'}) == 6 + 3 * int(correction)
    assert final['items'][1]['attempt'] == 1 + int(lost) + int(correction)
    if lost:
        hold, = [op for op in audit if op['event'] == 'cost_pending']
        assert hold['job'] == 2 and hold['facts']['provider']['charge'] == 'pending'
        assert [op['event'] for op in audit if op['run'] == hold['run']] == [
            'reserved', 'launched', 'uncertain', 'cost_pending']
        assert rows[0]['cost_pending'] == 1 and rows[0]['pending'] == 0
        assert rows[0]['used'] == 4 + 3 * correction and rows[1]['used'] == 3
        assert not gate['pending'] and final['executor_seat']['state'] == 'free'
        print('PASS: coordinator recovered lost paid response and accepted the next Sprint')
    print('PASS: two scopes, one synthetic paid call, no replay, held original unchanged, repair', correction)


if __name__ == '__main__':
    host, fixture, binary = [Path(f).resolve(strict=True) for f in sys.argv[1:]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or host == fixture:
        raise SystemExit('requires checks/s7_fixture.rs and assertions')
    trial(host, fixture, digest(host.read_bytes()), lambda p: test(p, binary, manual=True))
    trial(host, fixture, digest(host.read_bytes()), lambda p: test(p, binary))
    trial(host, fixture, digest(host.read_bytes()), lambda p: test(p, binary, 2))
    trial(host, fixture, digest(host.read_bytes()), lambda p: test(p, binary, lost=True))
    trial(host, fixture, digest(host.read_bytes()), lambda p: test(p, binary, 2, lost=True))
