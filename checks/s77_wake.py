"""S7.7e. Exercise cross-group wake-up only under the isolated S7 fixture."""
import json
import time


def _without_client(p, count):
    # No status requests or other HTTP traffic until the fixture has delivered.
    deadline = time.monotonic() + 30
    while True:
        found = len(list((p.path / 'runs').glob('*/result.json')))
        if found >= count:
            assert found == count, (found, count)
            return
        if p.p.poll() is not None or time.monotonic() >= deadline:
            raise TimeoutError(f'无客户端时只收到 {found}/{count} 份回件')
        time.sleep(.08)


def _queued(job):
    assert job['state'] == 'queued' and job['phase'] == 'work'
    assert job['run'] == job['attempt'] == job['task'] == 0


def _accept(p, job):
    assert job['state'] == 'acceptance' and job['attempt'] == 1
    p.action('accept', id=job['id'], attempt=job['attempt'], run=job['run'])


def _receipts(p, state, order):
    from __main__ import calls, native
    from s7_native import LABELS

    # Unlike check_runs, the chronological order can split one job around another.
    rows = calls(p)
    runs = [run for run, _, _ in rows]
    assert len(rows) == len(order) == len(set(runs)) and runs == sorted(runs)
    assert set(runs) == {int(d.name) for d in (p.path / 'runs').iterdir()}
    assert native(state)['used'] == state['executor_seat']['fence'] == len(rows)
    assert native(state)['remaining'] == 9 - len(rows) and native(state)['pending'] is None
    assert state['executor_seat']['state'] == 'free'
    jobs = state['items']
    assert [(j['id'], j['group']) for j in jobs] == [(1, 1), (2, 1), (3, 3)]
    for (run, phase, thread), (job_id, expected) in zip(rows, order):
        job = jobs[job_id - 1]
        assert phase == expected and job['attempt'] == 1
        assert thread == job['author' if phase == 'work' else 'reviewer']
        path = p.path / 'runs' / str(run)
        assert (path / 'started').is_file()
        result = json.loads((path / 'result.json').read_text(encoding='utf8'))
        assert result['run'] == run and result['thread'] == thread and not result['fault']
        if phase == 'work':
            assert job['candidate'] == 'candidate-' + LABELS[job_id - 1]
        if phase == 'review':
            assert job['run'] == run and job['review'] == 'PASS\nverified-' + LABELS[job_id - 1]


def _exercise(p, phase):
    from __main__ import (calls, grant, model, native, need, pool, requires,
                          scoped_budget, send, wait_for)
    from s7_native import approval, quiet

    (p.work / 'release-first').touch()
    p.action('new', title='A', detail='- S7-A1\n- S7-A2')
    p.action('new', title='B', detail='S7-B1')
    requires(p, 1, need('r'), phase=phase)
    approval(p, 0, 1)
    if phase == 'work':
        scoped_budget(p, 9, groups=[1])
        waiting = quiet(p, 0)
        assert native(waiting)['groups'] == [1] and native(waiting)['remaining'] == 9
        assert waiting['scheduler']['state'] == 'resource'
        for job in waiting['items']:
            _queued(job)
        assert not model(p)['leases']

    def steps(job_id):
        return [(job_id, stage) for stage in ('work', 'check', 'review')]

    # In the check case, A1 must keep its original task and candidate across B.
    split = int(phase == 'check')
    order = steps(1)[:split] + steps(3)
    budget = scoped_budget(p, 9, groups=[1, 3])
    _without_client(p, len(order))
    state = wait_for(p, lambda s: s['items'][2]['state'] == 'acceptance', 'B 独立完成')
    _receipts(p, state, order)
    assert state['scheduler']['state']=='acceptance' and state['scheduler']['item']==3
    first, second, other = state['items']
    _queued(second)
    if split:
        assert first['state'] == 'queued' and first['phase'] == 'check'
        assert first['run'] == calls(p)[0][0] and first['task'] > 0
    else:
        _queued(first)
    _accept(p, other)

    for reason in ('unregistered', 'permission'):
        waiting = quiet(p, len(order))
        assert waiting['items'][2]['state'] == 'done'
        assert waiting['items'][0] == first
        _queued(waiting['items'][1])
        sched = waiting['scheduler']
        assert sched['item'] == 1 and sched['state'] == 'resource' and sched['delay_ms'] is None
        center = waiting['team']['resource_center']
        assert not center['leases']
        row, = center['dependencies']['reverse']['r']
        assert row['job'] == 1 and row['phase'] == phase and row['current']
        assert row['status'] == reason
        if reason == 'unregistered':
            send(p, 'register', **pool('r'))

    permit = grant(p, 'r', [1], phases=[phase])
    order.extend(steps(1)[split:])
    _without_client(p, len(order))
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'A1 沿原号继续')
    _receipts(p, state, order)
    resumed, second, other = state['items']
    assert other['state'] == 'done'
    if split:
        assert resumed['task'] == first['task'] and resumed['author'] == first['author']
    _queued(second)
    _accept(p, resumed)

    order.extend(steps(2))
    _without_client(p, len(order))
    state = wait_for(p, lambda s: s['items'][1]['state'] == 'acceptance', 'A1 签收后 A2 实领')
    _receipts(p, state, order)
    _accept(p, state['items'][1])
    assert p.call('team', budget)['result'] == {'replay': True}
    final = quiet(p, 9)
    _receipts(p, final, order)
    assert all(j['state'] == 'done' for j in final['items'])
    assert len({j[k] for j in final['items'] for k in ('author', 'reviewer')}) == 6
    assert final['scheduler']['state'] == 'idle'
    goals = final['team']['board']['goals']
    assert len(goals) == 2 and all(g['integrated'] and not g['missing'] for g in goals)
    center = final['team']['resource_center']
    lease, = center['leases']
    assert (lease['job'], lease['phase'], lease['pool'], lease['grant']) == (1, phase, 'r', permit['id'])
    assert lease['run'] == calls(p)[order.index((1, phase))][0]
    assert lease['state'] == 'released' and center['pools'][0]['held'] == 0
    print(f'E: A1 waiting at {phase}, B first, A1 then A2, 9 distinct calls and one released lease')


def wake(p):
    _exercise(p, 'work')


def wake_check(p):
    _exercise(p, 'check')
