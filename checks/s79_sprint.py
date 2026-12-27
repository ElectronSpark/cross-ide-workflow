"""#73. Disposable pilots and an isolated synthetic executor.
python -I -B -u -X utf8 checks/s79_sprint.py EXE S7_FIXTURE_EXE
"""
from hashlib import sha256
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, quiet, scoped_budget, trial
from s77 import grant, need, pool, requires, send


def orders(p, *labels):
    p.request_timeout = 90
    state = p.status()
    assert state['mode'] == 'pilot' and not state['items']
    for label in labels:
        p.action('new', title=label, detail=label)


def sprint(state, sid=1):
    return state['team']['sprint']['rows'][sid - 1]


def wait(p, predicate):
    limit = time.monotonic() + 90
    while True:
        state = p.status()
        assert not state['issue']
        if predicate(state):
            return state
        if time.monotonic() >= limit:
            raise TimeoutError([(j['id'], j['state'], j['phase']) for j in state['items']])
        time.sleep(.12)


def stop(p):
    p.action('stop')
    assert p.p.wait(90) == 0


def send_scope(p, op, *, want=200, actor=1, **args):
    body = request(p, 'sprint', op, **args)
    return p.call('team', body, want=want, actor=actor).get('result')


def draft(p, jobs, *, target=False, budget=None, deadline=None, references=None, **changes):
    args = dict(name='Sprint trial', goal='synthetic acceptance', owner='controller', zone='+08:00',
                unit='dispatch', jobs=jobs, references=references or [], deadline=deadline,
                budget=budget, target=target)
    return send_scope(p, 'draft', **{**args, **changes})


def step(p, op, sid=1, **changes):
    row = sprint(p.status(), sid)
    args = dict(id=sid, version=row['version'], approved=True, reason='synthetic review')
    return send_scope(p, op, **{**args, **changes})


def start(p, jobs, **conditions):
    sid = draft(p, jobs, **conditions)['id']
    step(p, 'freeze', sid)
    step(p, 'start', sid)
    return sid


def members(p, status):
    query = dict(schema=1, kind='job', columns=['id', 'sprint', 'sprint_id'],
                 filter=dict(field='sprint', op='eq', value=status))
    flat = p.call('team', dict(area='filter', body=query))['result']
    state = p.status()
    assert flat['version'] == state['revision'] == state['team']['sprint']['revision']
    assert all(r['sprint'] == status for r in flat['rows'])
    scope = {m['job']: m['sprint'] for m in state['team']['sprint']['mapping']}
    assert all(r['sprint_id'] == scope[r['id']] for r in flat['rows'])
    return [r['id'] for r in flat['rows']]


def lifecycle(p):
    orders(p, 'S7-A2', 'S7-B1', 'S7-A1', 'S7-A2')
    assert members(p, 'unmapped') == [1, 2, 3, 4]
    p.issue(2)
    draft(p, [1], actor=2, target=True, want=409)
    assert 'sprint' not in p.view(2)
    for bad in (dict(), dict(deadline=1), dict(budget=0), dict(target=True, zone='+14:01'),
                dict(budget=2, unit='tokens'), dict(target=True, references=[1]),
                dict(target=True, unknown='x')):
        draft(p, [1], want=409, **bad)
    draft(p, [1, 2], references=[4], target=True)
    step(p, 'start', want=409)
    step(p, 'freeze', approved=False, want=409)
    step(p, 'freeze')
    step(p, 'start', version=1, want=409)
    draft(p, [1], target=True, want=409)
    assert members(p, 'member') == [1, 2]
    step(p, 'start')
    step(p, 'amend', add=[4], remove=[], want=409)
    step(p, 'amend', add=[3], remove=[], approved=False, want=409)
    step(p, 'amend', add=[3], remove=[])
    expanded = sprint(p.status())
    assert expanded['initial_total'] == 2 and expanded['total'] == 3
    step(p, 'amend', add=[], remove=[2])
    step(p, 'pause')
    time.sleep(1.1)
    step(p, 'resume')
    step(p, 'stop')
    step(p, 'close', backlog=[1], carry=[1, 3], want=409)
    step(p, 'close', backlog=[], carry=[3], want=409)
    step(p, 'close', backlog=[1], carry=[3])
    cmd = request(p, 'sprint', 'classify', approved=True, jobs=[4], line='continuous', reason='independent')
    p.call('team', cmd)
    assert p.call('team', cmd)['result'] == {'replay': True}
    assert members(p, 'member') == [] and members(p, 'outside') == [1, 2, 3, 4]
    result = sprint(p.status())
    assert result['state'] == 'closed' and result['blocked_seconds'] >= 1
    assert result['initial'] == [1, 2] and result['jobs'] == [1, 3] and result['references'] == [4]
    assert result['reasons'] == ['manual'] and not calls(p)
    stop(p)
    p.start()
    assert sprint(p.status()) == result and not calls(p)
    stop(p)
    print('PASS 范围核准、双分母、只读引用、版本、岗位、Filter、分类、冻结复盘与冷启')


def timed(p):
    orders(p, 'S7-A2')
    deadline = int(time.time()) + 10
    start(p, [1], deadline=deadline)
    state = wait(p, lambda s: sprint(s)['state'] == 'stopped')
    row = sprint(state)
    assert row['mode'] == 'time' and row['reasons'] == ['time'] and row['stopped_at'] == deadline
    scoped_budget(p, 3, groups=[1])
    assert sprint(quiet(p, 0))['missing'] == [1]
    step(p, 'close', carry=[], backlog=[1])
    stop(p)
    print('PASS 绝对截止、未交保留、到期后补通道仍不领取')


def goal(p):
    orders(p, 'S7-A2')
    start(p, [1], target=True)
    scoped_budget(p, 3, groups=[1])
    ready = wait(p, lambda s: s['items'][0]['state'] == 'acceptance')
    assert sprint(ready)['state'] == 'active' and sprint(ready)['covered'] == 0
    job = ready['items'][0]
    p.action('accept', id=job['id'], run=job['run'], attempt=job['attempt'])
    row = sprint(p.status())
    assert row['mode'] == 'goal' and row['reasons'] == ['goal'] and row['covered'] == 1
    assert row['used'] == row['settled'] == 3 and row['pending'] == 0
    step(p, 'close', carry=[], backlog=[])
    assert len(calls(p)) == 3
    stop(p)
    print('PASS 目标按原签收证据触发，待签收不计交付')


def prepaid(p):
    orders(p, 'S7-A1')
    start(p, [1], budget=1)
    scoped_budget(p, 3, groups=[1])
    state = wait(p, lambda s: s['busy'] and len(calls(p)) == 1)
    row = sprint(state)
    assert row['mode'] == 'budget' and row['reasons'] == ['budget']
    assert row['pending'] == row['used'] == 1 and row['settled'] == row['remaining'] == 0
    step(p, 'close', carry=[1], backlog=[], want=409)
    (p.work / 'release-first').touch()
    wait(p, lambda s: not s['busy'] and sprint(s)['pending'] == 0)
    row = sprint(quiet(p, 1))
    assert row['settled'] == row['late'] == 1 and row['missing'] == [1]
    assert row['operations'][0]['run'] == calls(p)[0][0]
    step(p, 'close', carry=[1], backlog=[])
    stop(p)
    print('PASS 首次预扣到界、在途不关闭、后到原件仅结一次')


def carry(p):
    orders(p, 'S7-A1', 'S7-B1')
    send(p, 'register', **pool('build'))
    for phase in ('work', 'check', 'review'):
        requires(p, 1, need('build'), phase=phase)
    requires(p, 2, need('build'))
    grant(p, 'build', [1, 2], phases=['work', 'check', 'review'])
    send_scope(p, 'classify', jobs=[2], line='continuous', approved=True, reason='unrelated')
    start(p, [1], target=True, budget=1, deadline=int(time.time())+600, references=[2])
    scoped_budget(p, 9, groups=[1, 2])
    state = wait(p, lambda s: s['busy'] and len(calls(p)) == 1)
    assert sprint(state)['mode'] == 'mixed' and sprint(state)['reasons'] == ['budget']
    p.action('pause')
    (p.work / 'release-first').touch()
    wait(p, lambda s: not s['busy'] and sprint(s)['settled'] == 1)
    assert quiet(p, 1)['paused']
    p.action('resume')
    ready = wait(p, lambda s: s['items'][1]['state'] == 'acceptance')
    assert sprint(ready)['used'] == 1 and len(calls(p)) == 4
    job = ready['items'][1]
    p.action('accept', id=2, run=job['run'], attempt=job['attempt'])
    step(p, 'close', carry=[1], backlog=[])
    old = sprint(p.status())
    assert old['covered'] == 0 and old['missing'] == [1] and old['late'] == 1
    assert start(p, [1], target=True) == 2
    assert members(p, 'member') == [1] and members(p, 'outside') == [2]
    assert native(quiet(p, 4))['remaining'] > 0
    scoped_budget(p, 2, groups=[1])
    assert sprint(quiet(p, 4), 2)['used'] == 0
    grant(p, 'build', [1], phases=['check', 'review'])
    job = wait(p, lambda s: s['items'][0]['state'] == 'acceptance')['items'][0]
    p.action('accept', id=1, run=job['run'], attempt=job['attempt'])
    current = p.status()
    new = sprint(current, 2)
    assert sprint(current) == old and new['reasons'] == ['goal'] and new['covered'] == 1
    assert new['settled'] == 2 and new['pending'] == 0
    assert len(calls(p)) == 6 and native(current)['used'] == 6
    ops = current['team']['command_center']['audit']['operations']
    for row in (old, new):
        for charge in row['operations']:
            linked = [o for o in ops if o['run'] == charge['run'] and o['event'] in ('reserved', 'receipt')]
            assert len(linked) == 2 and all(o['facts']['sprint']['id'] == row['id'] for o in linked)
    assert all('sprint' not in o['facts'] for o in ops if o['job'] == 2)
    step(p, 'close', 2, backlog=[], carry=[])
    stop(p)
    print('PASS 混合先到预算、连续线共享资源和停令、跨期重新核准、原操作不重复计费或交付')


if __name__ == '__main__':
    exe, fixture = (Path(path).resolve(strict=True) for path in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('须启用断言并使用独立编译的合成执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    for scenario in (lifecycle, timed, goal, prepaid, carry):
        trial(exe, fixture, digest, scenario)
