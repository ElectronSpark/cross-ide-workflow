"""#70. Synthetic wait graphs in an isolated pilot.
python -I -B -u -X utf8 checks/s79_waits.py EXE S7_FIXTURE_EXE
"""
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import MARKER, calls, scoped_budget, trial, wait_for
from s77 import grant, model, need, pool, requires, send
from s79_trees import read, setup as setup_tree
from s79_delivery import board, proof, single


def setup(p):
    """Three linked orders plus an independent control. No dispatch permission."""
    setup_tree(p)
    for label in ('S7-A1', 'S7-B2'):
        p.action('new', title=label, detail=label)
    # Four slots are free but the existing grant only covers two.
    requires(p, 2, need('compile', units=3))
    for job in (2, 3):
        send(p, 'depend', job=job, after=[job - 1], reason='synthetic order')
    return p.status()


def graph(p, kind='job', **query):
    return read(p, kind, area='waits', **query)['waits']


def exercise(p):
    setup(p)
    send(p, 'depend', 409, job=1, after=[3], reason='cycle')
    send(p, 'register', **pool('sk-hidden', 9, aliases=['private-branch']))
    requires(p, 4, need('private-branch'))
    p.issue(2)
    start = p.status()
    read(p, area='waits', actor=2, want=409)
    read(p, 'design', area='waits', want=409)
    read(p, area='waits', focus=9, want=409)
    read(p, area='waits', focus=2, filter=dict(field='id', op='eq', value=3), want=409)
    flat = read(p, area='filter', columns=['id'])
    linked = read(p, area='waits', columns=['id'], watermark=flat['watermark'], focus=3)
    assert linked['rows'] == flat['rows'] and linked['version'] == flat['version']
    view = linked['waits']
    jobs = {row['id']: row for row in view['jobs']}
    assert view['upstream'] == [1, 2] and view['downstream'] == [] and not view['closed']
    assert [r['id'] for r in view['roots']] == [1] and jobs[1]['channel_missing']
    assert jobs[2]['permission_missing'] and jobs[2]['after'] == [1] and jobs[3]['after'] == [2]
    c, = jobs[2]['needs'][0]['candidates']
    assert c['pool'] == 'builders' and c['free'] == 4 and c['units'] == 3
    assert all(name not in json.dumps(view) for name in ('sk-hidden', 'sk-alias', 'private-branch'))
    assert graph(p, focus=1)['downstream'] == [2, 3]
    assert not graph(p, filter=dict(field='id', op='eq', value=99))['jobs']
    single_hit = read(p, area='waits', filter=dict(field='id', op='eq', value=3), focus=3)
    assert single_hit['total'] == 1
    assert [(j['id'], j['matched']) for j in single_hit['waits']['jobs']] == [(1, False), (2, False), (3, True)]
    resources = graph(p, 'resource', filter=dict(field='id', op='eq', value='builders'), focus='builders')
    assert [j['id'] for j in resources['jobs']] == [1, 2, 3]
    end = p.status()
    for key in ('revision', 'items', 'serial', 'scheduler'):
        assert start[key] == end[key]
    p.team(1, 'move', id=1, version=1, column='hold')
    read(p, area='waits', watermark=flat['watermark'], want=409)
    assert graph(p)['jobs'][0]['stopped'] and not calls(p)
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 跨层原号、缺许可与通道、停令、权限、水位、闭环拒绝、调度不变')


def occupied(p):
    p.request_timeout = 90
    for label in ('S7-A1', 'S7-A2', 'S7-B1'):
        p.action('new', title=label, detail=label)
    send(p, 'register', **pool('builder', 3))
    send(p, 'register', **pool('alternate', 2))
    grant(p, 'builder', [1], units=2)
    grant(p, 'builder', [2, 3], units=2)
    grant(p, 'alternate', [3], units=2)
    requires(p, 1, need('builder', units=2))
    requires(p, 2, need('builder', units=2))
    requires(p, 3, need('builder', 'alternate', units=2, kind='any'))
    scoped_budget(p, 3, groups=[1])
    state = wait_for(p, lambda s: s['busy'] and (p.work / 'fixture.calls').is_file(), '等待持有')
    run = state['items'][0]['run']
    view = graph(p, focus=1)
    assert not view['closed'] and view['downstream'] == [2]
    assert any(e['job'] == 1 and e['run'] == run for e in view['edges'] if e['kind'] == 'held')
    first = view['jobs'][1]['needs'][0]['candidates'][0]
    assert first['status'] == 'busy' and first['free'] == 1 and first['holders'] == [1]
    assert view['jobs'][2]['needs'][0]['picked'] == 1
    assert graph(p, focus=2)['upstream'] == [1] and not graph(p, focus=3)['upstream']
    assert len(calls(p)) == 1
    (p.work / 'release-first').touch()
    wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '等待归还')
    assert not graph(p, focus=2)['upstream']
    original = model(p)['leases']
    send(p, 'status', pool='builder', generation=1, capacity=4, online=True, evidence='after release')
    changed = graph(p)
    change, = changed['changes']
    assert change == dict(job=1, run=run, phase='work', pool='builder', before=1, after=2)
    assert not changed['redo'] and not changed['closed'] and model(p)['leases'] == original
    assert len(calls(p)) == 3
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 原操作持有、多容量、备选池、归还后换代、原票与耗用不变')


def evidence(p):
    _, receipt = single(p)
    fields = {k: v for k, v in receipt.items() if k not in ('attempt', 'run')}
    board(p, 'delivery_scope', **fields, integration=True, release=True, reason='synthetic')
    first = proof(p, receipt, 'integration', 'independent-input')['proof']
    for stage in ('verification', 'release'):
        proof(p, receipt, stage, stage + '-result')
    assert not graph(p)['redo']
    board(p, 'delivery_revoke', **fields, proof=first, reason='synthetic invalidation')
    lost = graph(p)
    assert lost['redo'] == [2] and lost['preserved'] == [1]
    assert [s['stage'] for s in lost['redo_steps']] == ['integration', 'verification', 'release']
    for stage in ('integration', 'verification', 'release'):
        proof(p, receipt, stage, 'repaired-' + stage)
    assert not graph(p)['redo'] and len(calls(p)) == 6
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 原证失效沿绑定阶段传播，独立签收保留，补证后清除')


if __name__ == '__main__':
    exe, fixture = (Path(path).resolve(strict=True) for path in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('须启用断言并使用独立编译的合成执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    for scenario in (exercise, occupied, evidence):
        trial(exe, fixture, digest, scenario)
