"""#71, isolated HTTP pilots only. Requires a separately built checks/s7_fixture.rs."""
from copy import deepcopy
from hashlib import sha256
from pathlib import Path
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot, trial
from s4b_web import budget, request
from s7_native import MARKER, trial as execution, calls, native, scoped_budget, wait_for


def read(p, op, *, actor=1, want=200, **fields):
    return p.call('team', dict(area='workflow_query', body=dict(op=op, **fields)), actor, want).get('result')


def write(p, op, *, want=200, actor=1, **fields):
    return p.call('team', request(p, 'workflow', op, **fields), actor, want).get('result')


def catalog(p):
    return read(p, 'catalog')


def preview(p, definition, id=0, base=0, **fields):
    return read(p, 'preview', id=id, base=base, definition=definition, **fields)


def publish(p, definition, id=0, base=0, **fields):
    check = preview(p, definition, id, base, **fields)
    assert check['ok'], check['issues']
    return write(p, 'publish', id=id, base=base, definition=definition, preview=check['preview'],
                 reason='synthetic definition', **fields)


def binding(p, job, id, version):
    return read(p, 'binding', job=job, id=id, version=version)


def approve(p, job, id, version):
    check = binding(p, job, id, version)
    assert check['ok'], check['issues']
    return write(p, 'approve', job=job, id=id, version=version, digest=check['digest'],
                 binding=check['binding'], until=int(time.time()) + 300, reason='pilot scope')['approval']


def bind(p, job, id, version, approval):
    return write(p, 'bind', job=job, id=id, version=version, approval=approval,
                 digest=binding(p, job, id, version)['digest'])


def stop(p):
    p.action('stop')
    assert p.p.wait(90) == 0


def guard_cases(p):
    before = p.status()
    data = catalog(p)
    assert data['revision'] == before['team']['version'] and not data['templates']
    assert all(preview(p, data[k])['ok'] for k in ('example', 'branch_example', 'parallel_example'))
    flow = data['branch_example']
    missing = preview(p, flow, facts={})
    assert not missing['ok'] and any(i['code'] == 'missing_fact' for i in missing['issues'])
    assert not preview(p, flow, facts={'requires_review': False})['ok']
    sample = preview(p, flow, facts={'requires_review': True})
    assert sample['ok'] and 'verify' in sample['plan']['nodes']
    invalid = deepcopy(flow)
    invalid['nodes'] = [node for node in flow['nodes'] if node['kind'] != 'review']
    bad = preview(p, invalid)
    assert not bad['ok'] and bad['issues']
    assert p.status()['revision'] == before['revision']
    write(p, 'publish', id=0, base=0, definition=invalid, preview=bad['preview'], reason='no review', want=409)
    read(p, 'catalog', extra=1, want=409)
    p.issue(4)
    read(p, 'catalog', actor=4, want=409)
    p.action('new', title='original', detail='synthetic A')
    p.action('new', title='other', detail='synthetic B')
    write(p, 'publish', id=0, base=0, definition=flow, preview=sample['preview'], reason='stale',
          facts={'requires_review': True}, want=409)
    assert not catalog(p)['templates']
    check = preview(p, flow)
    args = dict(id=0, base=0, definition=flow, preview=check['preview'], reason='version one')
    write(p, 'publish', actor=4, want=409, **args)
    write(p, 'publish', want=409, execute=True, **args)
    req = request(p, 'workflow', 'publish', **args)
    one = p.call('team', req)['result']
    assert one['version'] == one['id'] == 1 and not one['dispatched']
    assert p.call('team', req)['result'] == {'replay': True}
    assert not preview(p, flow, 1, 1)['ok']
    check = binding(p, 1, 1, 1)
    auth = dict(job=1, id=1, version=1, digest=one['digest'], binding=check['binding'], reason='original')
    write(p, 'approve', until=int(time.time()), want=409, **auth)
    first = approve(p, 1, 1, 1)
    write(p, 'approve', until=int(time.time())+100, want=409, **auth)
    use = dict(job=1, id=1, version=1, digest=one['digest'], approval=first)
    write(p, 'bind', want=409, **dict(use, job=2))
    write(p, 'bind', want=409, **dict(use, digest='0'*64))
    p.action('pause')
    write(p, 'bind', want=409, **use)
    write(p, 'revoke', approval=first, reason='on hold')
    p.action('resume')
    write(p, 'bind', want=409, **use)
    second = approve(p, 1, 1, 1)
    assert bind(p, 1, 1, 1, second)['instance'] == 1
    revised = data['parallel_example']
    diff = preview(p, revised, 1, 1)
    assert diff['ok'] and diff['old'] == flow and diff['new'] == revised
    assert [r['job'] for r in diff['affected']] == [1]
    two = publish(p, revised, 1, 1)
    read(p, 'preview', id=1, base=1, definition=flow, want=409)
    write(p, 'bind', want=409, **dict(use, approval=second, version=2, digest=two['digest']))
    third = approve(p, 1, 1, 2)
    assert bind(p, 1, 1, 2, third)['instance'] == 2
    write(p, 'bind', want=409, **dict(use, approval=second))
    write(p, 'withdraw', id=1, version=2, digest=two['digest'], reason='retired')
    assert not binding(p, 2, 1, 2)['ok']
    data = catalog(p)
    assert data['templates'][0]['versions'][0]['definition'] == flow
    assert data['templates'][0]['versions'][1]['diff'] == diff['diff']
    assert [i['status'] for i in data['instances']] == ['superseded', 'queued']
    assert not list((p.path/'runs').iterdir()) and p.status()['executor_seat']['state'] == 'free'
    stop(p)
    print('PASS preview, guards, independent approval, safe rebind, immutable history, withdrawal, no launch')


def execution_cases(p):
    p.action('new', title='workflow', detail='S7-A1')
    flow = catalog(p)['branch_example']
    publish(p, flow)
    a = approve(p, 1, 1, 1)
    assert bind(p, 1, 1, 1, a)['instance'] == 1
    two = publish(p, catalog(p)['example'], 1, 1)
    assert two['version'] == 2
    scoped_budget(p, 3, groups=[1])
    wait_for(p, lambda s: native(s)['pending'] and len(calls(p)) == 1, '制作尚未启动')
    assert not binding(p, 1, 1, 2)['ok']
    write(p, 'revoke', approval=a, reason='stop once current run settles')
    assert native(p.status())['pending'] == calls(p)[0][0]
    (p.work/'release-first').touch()
    state = wait_for(p, lambda s: s['items'][0]['phase'] == 'check', '原号收件')
    assert state['items'][0]['candidate'] == 'candidate-S7-A1'
    assert native(state)['used'] == 1 and native(state)['pending'] is None
    assert state['executor_seat']['state'] == 'free'
    row = state['team']['resource_center']['queue'][0]
    assert row['reason'] == '工作流待核' and not row['eligible'], row
    assert state['team']['command_center']['next']['1']['kind'] == 'blocked'
    before = catalog(p)['instances'][0]
    assert before['status'] == 'blocked' and before['version'] == 1
    assert before['phase'] == before['node'] == 'check' and 'verify' in before['plan']['nodes']
    time.sleep(1.25)
    assert len(calls(p)) == 1 and native(p.status())['used'] == 1
    stop(p)
    p.start()
    assert catalog(p)['instances'][0] == before
    assert not binding(p, 1, 1, 2)['ok']
    b = approve(p, 1, 1, 1)
    assert bind(p, 1, 1, 1, b)['instance'] == 1
    scoped_budget(p, 2, groups=[1])
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '冻结版本接续')
    assert [r[1] for r in calls(p)] == ['work', 'check', 'review']
    job = state['items'][0]
    action = dict(op='accept', id=1, attempt=job['attempt'], run=job['run'])
    write(p, 'revoke', approval=b, reason='check signature gate')
    p.call('command', dict(action, request=str(uuid.uuid4())), want=409)
    budget(p, 0)
    c = approve(p, 1, 1, 1)
    assert bind(p, 1, 1, 1, c)['instance'] == 1
    p.action(**action)
    data = catalog(p)
    proof = data['instances'][0]
    assert len(data['instances']) == 1 and proof['status'] == 'done'
    assert proof['version'] == 1 and proof['approvals'] == [a, b, c]
    assert data['templates'][0]['latest'] == 2 and proof['plan'] == before['plan']
    for event in ('reserved', 'receipt'):
        rows = [r for r in proof['operations'] if r['event'] == event]
        assert [(r['run'], r['node']) for r in rows] == [(n, k) for n, k, _ in calls(p)]
        assert [r['approval'] for r in rows] == [a, b, b]
    accepted = proof['operations'][-1]
    assert (accepted['node'], accepted['event'], accepted['approval']) == ('accept', 'accepted', c)
    assert len(calls(p)) == 3
    stop(p)
    print('PASS revoke during run, settle original, cold resume v1 with v2 default, signature gate, 3 calls')


if __name__ == '__main__':
    exe, fixture = (Path(f).resolve(strict=True) for f in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('请启用断言并指定独立编译的 checks/s7_fixture.rs 假执行器')
    Pilot.request_timeout = 90
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    with trial(exe) as p:
        guard_cases(p)
    execution(exe, fixture, digest, execution_cases)
