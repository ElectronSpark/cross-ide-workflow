"""S7.8b queue scope, fresh pilots with the S7 synthetic executor only.

python -I -B -X utf8 checks/s78_queue.py EXE FIXTURE_EXE
"""
from hashlib import sha256
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import LABELS, MARKER, calls, native, quiet, scoped_budget, trial, wait_for
from s76 import center, post
from s77 import model, send
from s77_wake import _accept, _queued, _without_client


def rejected(p, area, op, expected, **fields):
    before = p.status()
    cmd = request(p, area, op, **fields)
    for _ in range(2):
        assert expected in p.call('team', cmd, want=409)['error']
    after = p.status()
    for key in ('revision', 'serial', 'items', 'executor_seat'):
        assert before[key] == after[key], key
    assert native(before) == native(after)
    for key in ('answers', 'permits', 'audit'):
        assert before['team']['command_center'][key] == after['team']['command_center'][key]
    for key in ('events', 'version', 'queue', 'leases'):
        assert before['team']['resource_center'][key] == after['team']['resource_center'][key]
    assert not calls(p)


def exercise(p):
    (p.work / 'release-first').touch()
    for title, label in zip('ABC', LABELS):
        p.action('new', title=title, detail=label)
    p.action('pause')
    # A non-contiguous grant alone is valid. It must not let C jump past B.
    scoped_budget(p, 9, groups=[1, 3])
    rejected(p, 'resource_center', 'depend', '#1 等 #3，目标 2 未批',
             job=1, after=[3], reason='direct conflict')
    send(p, 'depend', job=1, after=[2], reason='awaiting approval')
    rejected(p, 'resource_center', 'depend', '#1 → #2 → #3',
             job=2, after=[3], reason='indirect conflict')
    p.action('resume')
    waiting = quiet(p, 0)
    assert waiting['scheduler']['item'] == 1 and not model(p)['leases']
    assert all('scope_conflict' not in row for row in model(p)['queue'])
    p.action('pause')
    until = int(time.time()) + 120
    post(p, 'narrow', groups=[1], limit=5, until=until, evidence='reduce while paused')
    send(p, 'depend', job=2, after=[3], reason='chain')
    version = native(p.status())['version']
    proposed = dict(version=version, groups=[1, 3], limit=9, until=until, evidence='synthetic')
    rejected(p, 'gateway', 'codex_budget', '#1 → #2 → #3', **proposed)
    send(p, 'depend', job=1, after=[3], reason='direct dependency')
    rejected(p, 'gateway', 'codex_budget', '#1 等 #3，目标 2 未批', **proposed)
    rejected(p, 'resource_center', 'depend', '1 → 3 → 1', job=3, after=[1], reason='reverse')
    assert native(p.status())['remaining'] == 5
    post(p, 'withdraw', evidence='retire original scope')
    assert not native(p.status())['remaining']
    p.action('resume')

    # Answering alone does not spend the budget. Explicitly activate the prefix.
    rows = [r for r in center(p)['requests'] if r['active'] and r['kind'] == 'dispatch']
    assert [r['group'] for r in rows] == [1, 2, 3]
    keys = [r['key'] for r in rows]
    until = int(time.time()) + 300
    post(p, 'ballot', answers=[dict(key=k, choice='approve', reason='synthetic',
                                    until=until, limit=9) for k in keys])
    proposed = dict(limit=9, until=until, evidence='all three original targets')
    rejected(p, 'command_center', 'activate', '从队首逐项选取', keys=keys[::2], **proposed)
    post(p, 'activate', keys=keys, **proposed)
    for step, index in enumerate((2, 0, 1), 1):
        count = step * 3
        _without_client(p, count)
        wait_for(p, lambda s: s['items'][index]['state'] == 'acceptance', 'waiting for sign-off')
        state = quiet(p, count)
        job = state['items'][index]
        assert native(state)['remaining'] == 9 - count
        assert job['id'] == index + 1 and job['candidate'] == 'candidate-' + LABELS[index]
        assert job['run'] == calls(p)[count - 1][0]
        assert [phase for _, phase, _ in calls(p)[-3:]] == ['work', 'check', 'review']
        if step == 1:
            for successor in state['items'][:2]:
                _queued(successor)
        _accept(p, job)
    final = quiet(p, 9)
    assert all(j['state'] == 'done' for j in final['items'])
    assert final['scheduler']['state'] == 'idle' and not model(p)['queue']
    print('S7.8b: direct and indirect waits rejected, original scope preserved, C then A then B')


if __name__ == '__main__':
    exe, fixture = (Path(s).resolve(strict=True) for s in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Requires checks/s7_fixture.rs and assertions')
    trial(exe, fixture, sha256(exe.read_bytes()).hexdigest(), exercise)
