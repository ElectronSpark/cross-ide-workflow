"""S7.9 排程与真实宿主派发。只使用全新 pilot 和 S7 合成执行器。

python -I -B -X utf8 checks/s79_dispatch.py EXE FIXTURE_EXE
"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s4_web import Pilot
from s7_native import MARKER, approval, calls, native, quiet, scoped_budget, trial, wait_for
from s76 import center, post
from s77_wake import _accept, _queued, _without_client
from s78_queue import rejected


# #1 模拟旧队首。#4 原为队尾。两个同标签的回件必须按原操作号和席位分别核对。
ORDER = [4, 2, 1, 3]
LABELS = {4: 'S7-A1', 2: 'S7-A2', 1: 'S7-B1', 3: 'S7-A2'}
PLAN = dict(version=0, groups=ORDER, reason='synthetic dispatch order')


def approvals(p, until):
    keys = {r['group']: r['key'] for r in center(p)['requests']
            if r['kind'] == 'dispatch' and r['active']}
    assert set(keys) == set(ORDER)
    selected = [keys[i] for i in ORDER[:2]]
    post(p, 'ballot', answers=[dict(key=k, choice='approve', reason='synthetic',
                                    limit=9, until=until) for k in selected])
    return selected


def wait_receipts(p, count):
    # s77_wake uses 30-second windows. On a slow disk only extend the local
    # file observation, never resubmit an acceptance or a dispatch request.
    for window in range(6):
        try:
            return _without_client(p, count)
        except TimeoutError:
            if p.p.poll() is not None or window == 5:
                raise
            found = len(list((p.path / 'runs').glob('*/result.json')))
            print(f'Local receipts {found}/{count}, waiting without HTTP', flush=True)


def sign_off(p, step, remaining, permit=None):
    job_id = ORDER[step - 1]
    # No HTTP call after activation or the previous sign-off until all three
    # result files exist. A page refresh must not be necessary for progress.
    count = step * 3
    wait_receipts(p, count)
    wait_for(p, lambda s: s['items'][job_id - 1]['state'] == 'acceptance', '待签收')
    state = quiet(p, count)
    assert state['scheduler']['item'] == job_id and state['scheduler']['state'] == 'acceptance'
    assert native(state)['remaining'] == remaining
    assert state['team']['planning']['groups'] == ORDER[step - 1:]
    jobs = state['items']
    assert [(j['id'], j['group']) for j in jobs] == [(i, i) for i in range(1, 5)]
    for prior in ORDER[:step - 1]:
        assert jobs[prior - 1]['state'] == 'done'
    for later in ORDER[step:]:
        _queued(jobs[later - 1])
    job = jobs[job_id - 1]
    assert job['candidate'] == 'candidate-' + LABELS[job_id]
    assert job['review'] == 'PASS\nverified-' + LABELS[job_id]
    command = state['team']['command_center']
    current = command['permits'][-1]
    if permit is None:
        assert current['groups'] == [1, 3] and current['op'] == 'codex_budget'
        permit = current['id']
    assert current['id'] == permit
    audit = command['audit']
    assert audit['ok']
    reservations = [row for row in audit['operations'] if row['event'] == 'reserved']
    records = calls(p)
    assert len(reservations) == count
    assert [r['run'] for r in reservations] == [r[0] for r in records]
    assert [r['job'] for r in reservations] == [j for j in ORDER[:step] for _ in range(3)]
    assert [phase for _, phase, _ in records[-3:]] == ['work', 'check', 'review']
    assert job['run'] == records[-1][0] and job['reviewer'] != job['author']
    for row, (run, phase, thread) in zip(reservations[-3:], records[-3:]):
        assert row['phase'] == phase and row['permit'] == permit
        assert thread == job['author' if phase == 'work' else 'reviewer']
        path = p.path / 'runs' / str(run)
        assert (path / 'started').is_file()
        result = json.loads((path / 'result.json').read_bytes())
        assert result['run'] == run and result['thread'] == thread and not result['fault']
    _accept(p, job)
    print(f'Accepted #{job_id}, {count} distinct stage receipts, {remaining} charges left', flush=True)
    return permit


def exercise(p):
    p.request_timeout = 60
    for title, detail in [('parked', 'deferred original'), ('second', 'S7-A2'),
                          ('guard', 'last S7-A2'), ('tail', 'S7-A1')]:
        p.action('new', title=title, detail=detail)
    scoped_budget(p, 9, groups=[4])
    before = approval(p, 0, 1)
    assert native(before)['remaining'] == 9 and native(before)['groups'] == [4]
    rejected(p, 'planning', 'order', '撤销当前通道额度', **PLAN)
    post(p, 'withdraw', evidence='retire the legacy grant')
    until = int(time.time()) + 1800
    old = approvals(p, until)
    before = p.status()
    cmd = request(p, 'planning', 'order', **PLAN)
    assert p.call('team', cmd)['result']['dispatched'] is False
    state = approval(p, 0, 4)
    assert before['items'] == state['items'] and native(before)['version'] == native(state)['version']
    assert [row['job'] for row in state['team']['resource_center']['queue']] == ORDER
    assert not any(r['active'] and r['key'] in old for r in center(p)['requests'])
    options = dict(limit=9, until=until, evidence='two approved groups')
    rejected(p, 'command_center', 'activate', '核对派发申请', keys=old, **options)
    scoped_budget(p, 9, groups=[4, 1], want=409)
    selected = approvals(p, until)
    assert set(old).isdisjoint(selected)
    rejected(p, 'command_center', 'activate', '从队首逐项选取', keys=selected[::-1], **options)
    post(p, 'activate', keys=selected, **options)
    state = wait_for(p, lambda s: s['busy'] and bool(calls(p)), '原队尾实领')
    first, = calls(p)
    assert first[1] == 'work' and state['items'][3]['state'] == 'running'
    assert state['scheduler']['item'] == 4 and state['executor_seat']['state'] == 'held'
    assert first[0] == native(state)['pending'] == state['items'][3]['run'] == state['executor_seat']['run']
    assert native(state)['groups'] == ORDER[:2] and native(state)['used'] == 1
    permit = state['team']['command_center']['permits'][-1]
    assert permit['op'] == 'activate' and permit['groups'] == ORDER[:2]
    running = request(p, 'planning', 'order', version=1, groups=[1, 2, 3, 4], reason='attempt during work')
    assert '在途' in p.call('team', running, want=409)['error']
    locked = p.status()
    assert native(locked)['pending'] == first[0] and locked['team']['planning']['version'] == 1
    (p.work / 'release-first').touch()
    print('Original tail #4 holds the first ticket. Releasing the fixture.', flush=True)
    sign_off(p, 1, 6, permit['id'])
    sign_off(p, 2, 3, permit['id'])
    # The unused three charges cannot be transferred to either original.
    state = approval(p, 6, 1)
    assert native(state)['remaining'] == 3 and native(state)['groups'] == ORDER[:2]
    assert p.call('team', cmd)['result'] == {'replay': True}
    for i in (1, 3):
        _queued(state['items'][i - 1])
    print('Legacy grant blocked reordering. Stale approvals refused. Tail #4 then #2, six calls.')

    post(p, 'withdraw', evidence='close completed prefix')
    p.team(1, 'move', id=1, column='hold', version=state['items'][0]['plan']['version'])
    scoped_budget(p, 6, groups=[1, 3])
    state = quiet(p, 6)
    assert state['scheduler']['state'] == 'held' and state['scheduler']['item'] == 1
    assert native(state)['remaining'] == 6
    head, guard = state['team']['resource_center']['queue']
    assert head['job'] == 1 and guard['job'] == 3 and guard['queue_barrier'] == 1
    _queued(state['items'][2])
    post(p, 'withdraw', evidence='retire held grant before attaching the brief')
    p.team(1, 'move', id=1, column='todo', version=state['items'][0]['plan']['version'],
           brief=LABELS[1])
    state = approval(p, 6, 1)
    assert state['items'][0]['detail'] == 'deferred original'
    assert state['items'][0]['plan']['brief'] == LABELS[1]
    p.call('team', request(p, 'gateway', 'codex_budget', version=native(state)['version'],
                           until=int(time.time()) + 1800, limit=6, groups=[1, 3],
                           evidence='synthetic recovery of original orders'))
    permit_id = sign_off(p, 3, 3)
    sign_off(p, 4, 0, permit_id)
    final = quiet(p, 12)
    assert len(set(run for run, _, _ in calls(p))) == 12
    assert final['scheduler']['state'] == 'idle' and not final['team']['resource_center']['queue']
    assert all(j['state'] == 'done' for j in final['items'])
    assert final['team']['planning']['version'] == 1 and not final['team']['planning']['groups']
    assert final['team']['command_center']['audit']['ok']
    p.action('stop')
    assert p.p.wait(60) == 0
    print('Unapproved and held barriers kept. Original #1 then #3, twelve distinct calls and four sign-offs.')


if __name__ == '__main__':
    exe, fixture = (Path(s).resolve(strict=True) for s in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Requires checks/s7_fixture.rs and assertions')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest(), flush=True)
    Pilot.request_timeout = 60  # also cover startup of this standalone pilot
    trial(exe, fixture, digest, exercise)
