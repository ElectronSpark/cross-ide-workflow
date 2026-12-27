"""#54. Current permission gaps, original channel approvals and isolated resumption.

python -I -B -u -X utf8 checks/s79_actions.py EXE S7_FIXTURE_EXE
"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, scoped_budget, trial
from s76 import check_advice, post
from s77 import grant, need, pool, requires, send


def actions(p):
    state = p.status()
    resource = state['team']['resource_center']
    center = state['team']['command_center']
    rows = resource['actions']
    assert rows == center['resource_actions']
    assert len({(r['job'], r['kind'], r['cause']) for r in rows}) == len(rows)
    assert len({r['key'] for r in rows}) == len(rows)
    for job in state['items']:
        advice = center['next'][str(job['id'])]
        assert advice['resource_actions'] == [row for row in rows if row['job'] == job['id']]
    return rows


def current(p, job):
    rows = p.status()['team']['command_center']['requests']
    row, = [r for r in rows if r['active'] and r['kind'] == 'dispatch' and r['job'] == job]
    return row


def setup(p):
    """Two same-title orders, same canonical pool. #2 also awaits acceptance of #1."""
    p.request_timeout = 90
    assert not p.status()['items'] and p.status()['mode'] == 'pilot'
    p.action('new', title='same title', detail='S7-A2')
    p.action('new', title='same title', detail='S7-B1')
    send(p, 'register', **pool('build', capacity=3, aliases=['worker']))
    send(p, 'depend', job=2, after=[1], reason='wait for original')
    requires(p, 1, need('worker'))
    requires(p, 2, need('build'))
    first, second = actions(p)
    assert first['job'] == 1 and second['job'] == 2
    assert first['can_grant'] and not second['can_grant'] and second['after'] == [1]
    assert first['cause'] == second['cause'] and first['key'] != second['key']
    assert first['candidates'][0]['pool'] == 'build'
    assert first['candidates'][0]['name'] == 'worker'
    assert first['kind'] == 'permission' and second['blocked']
    return first, second


def authorize(p, row, want=200, actor=1, **override):
    fields = dict(key=row['key'], job=row['job'], pool='build',
                  until=int(time.time()) + 900, evidence='trial permission')
    return send(p, 'grant_need', want, actor, **dict(fields, **override))


def approve(p, row, want=200):
    return post(p, 'ballot', want, answers=[dict(key=row['key'], choice='approve', reason='trial',
                                                 limit=3, until=int(time.time()) + 900)])


def received(p, job, count):
    # Observe the fixture's run ledger first. No GET is needed to keep dispatch moving.
    deadline = time.monotonic() + 120
    while len(calls(p)) < count:
        if time.monotonic() > deadline:
            raise TimeoutError((job, len(calls(p))))
        time.sleep(.15)
    while True:
        state = p.status()
        item = state['items'][job-1]
        assert not state['issue'] and item['state'] not in ('returned', 'blocked', 'uncertain')
        if item['state'] == 'acceptance':
            break
        if time.monotonic() > deadline:
            raise TimeoutError((job, item['state']))
        time.sleep(.15)
    assert state['scheduler']['item'] == job and native(state)['pending'] is None
    assert native(state)['used'] == count and len(calls(p)) == count
    leases = state['team']['resource_center']['leases']
    tickets = [l for l in leases if l['job'] == job]
    assert len(tickets) == 1 and tickets[0]['state'] == 'released'
    trace = state['team']['command_center']['audit']
    assert trace['ok'] and item['author'] != item['reviewer']
    reserved = [r for r in trace['operations'] if r['job'] == job and r['event'] == 'reserved']
    assert [r['phase'] for r in reserved] == ['work', 'check', 'review']
    assert tickets[0]['run'] == reserved[0]['run']
    assert len({r['run'] for r in reserved}) == 3
    for r in reserved:
        path = p.path / 'runs' / str(r['run'])
        assert (path / 'started').is_file()
        result = json.loads((path / 'result.json').read_bytes())
        assert result['run'] == r['run'] and not result['fault']
    p.action('accept', id=job, run=item['run'], attempt=item['attempt'])


def exercise(p):
    first, second = setup(p)
    a, b = current(p, 1), current(p, 2)
    assert a['title'] == b['title'] and a['key'] != b['key']
    assert a['approval'] == b['approval'] == 'approval'
    assert check_advice(p, 1, 'resource', '下一步？')['key'] == a['key']
    assert check_advice(p, 2, 'waiting', '下一步？')['key'] == b['key']
    p.issue(22)
    assert 'resource_center' not in p.view(22) and 'command_center' not in p.view(22)
    before = p.status()
    authorize(p, first, 409, actor=22)
    authorize(p, second, 409)
    for patch in [dict(job=2), dict(key=b['key']), dict(pool='worker'), dict(until=1),
                  dict(until=int(time.time()) + 86460), dict(evidence=' '), dict(delegate=True),
                  dict(actions=['write']), dict(units=2), dict(phase='review')]:
        authorize(p, first, 409, **patch)
    approve(p, first, 409)
    assert actions(p) == [first, second]
    after = p.status()
    assert before['revision'] == after['revision'] and not calls(p)
    assert before['team']['command_center'] == after['team']['command_center']
    assert not after['team']['resource_center']['grants']
    print('PASS 原申请、同名异单、同池不同前置、越权与扩大范围均按原号核对')

    stale = request(p, 'resource_center', 'grant_need', key=first['key'], job=1, pool='build',
                    until=int(time.time()) + 900, evidence='stale page')
    requires(p, 1, need('worker', units=2), version=1)
    revised = actions(p)[0]
    assert revised['version'] == 2 and revised['key'] != first['key']
    assert revised['cause'] != first['cause']
    p.call('team', stale, want=409)
    authorize(p, first, 409)
    req = request(p, 'resource_center', 'grant_need', key=revised['key'], job=1, pool='build',
                  until=int(time.time()) + 900, evidence='original permission')
    granted = p.call('team', req)['result']
    assert granted['key'] == revised['key'] and granted['jobs'] == [1] and granted['version'] == 2
    assert p.call('team', req)['result'] == {'replay': True}
    p.call('team', dict(req, body=dict(req['body'], job=2)), want=409)
    authorize(p, revised, 409)
    ticket, = p.status()['team']['resource_center']['grants']
    scope = ticket['scope']
    assert scope['actions'] == ['use'] and scope['jobs'] == [1] and scope['phases'] == ['work']
    assert not scope['delegate'] and scope['parent'] is None and scope['units'] == 2
    assert ticket['id'] == granted['id'] and scope['pool'] == 'build'
    assert current(p, 1)['key'] == a['key'] and not calls(p)
    assert [r['job'] for r in actions(p)] == [2]
    assert not approve(p, a)['activated']
    assert current(p, 1)['approval'] == 'activate' and current(p, 2)['approval'] == 'approval'
    assert not calls(p) and not native(p.status())['enabled']
    post(p, 'activate', keys=[a['key']], limit=3, until=int(time.time()) + 600, evidence='trial')
    received(p, 1, 3)
    approve(p, b, 409)
    assert current(p, 2)['key'] != b['key']
    assert [r['job'] for r in actions(p)] == [2]
    print('PASS 旧需求拒办，按本版窄授权，答复不启用，显式启用仅实领一次')

    scoped_budget(p, 3, groups=[2])
    row, = actions(p)
    assert row['can_grant'] and row['after'] == [] and len(calls(p)) == 3
    req = request(p, 'resource_center', 'grant_need', key=row['key'], job=2, pool='build',
                  until=int(time.time()) + 900, evidence='last required permission')
    p.call('team', req)
    received(p, 2, 6)
    assert p.call('team', req)['result'] == {'replay': True}
    assert not actions(p) and len(calls(p)) == 6
    assert len(p.status()['team']['resource_center']['grants']) == 2
    events = [e for e in p.status()['team']['resource_center']['events'] if e['op'] == 'grant_need']
    assert [(e['detail']['job'], e['detail']['key']) for e in events] == [(1, revised['key']), (2, row['key'])]
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 原前置签收，已有有效额度后只补许可，原号续领且无重复预扣')


def alternatives(p):
    p.request_timeout = 90
    p.action('new', title='alternatives', detail='S7-A2')
    for name in ('build', 'other', 'optional'):
        send(p, 'register', **pool(name))
    requires(p, 1, need('build', 'other', kind='any'), need('optional', kind='optional'),
             need('later', when='retry'))
    requires(p, 1, need('future'), phase='check')
    row, = actions(p)
    assert row['missing'] == 1 and len(row['candidates']) == 2 and row['part'] == 1
    send(p, 'status', pool='other', generation=1, capacity=2, online=True, evidence='new capacity')
    authorize(p, row, 409, pool='other')
    row, = actions(p)
    assert row['candidates'][1]['generation'] == 2
    authorize(p, row, pool='other')
    assert not actions(p)
    authorize(p, row, 409)
    send(p, 'revoke', id=1, reason='test recurrence')
    new, = actions(p)
    assert row['cause'] == new['cause'] and row['key'] != new['key']
    authorize(p, row, 409)
    p.action('pause')
    assert not actions(p)[0]['can_grant']
    authorize(p, new, 409)
    p.action('resume')
    grant(p, 'build', [1])
    requires(p, 1, need('build', 'other', 'unknown', kind='n', count=2), version=1)
    row, = actions(p)
    assert row['picked'] == row['missing'] == 1 and len(row['candidates']) == 1
    send(p, 'fault', pool='other', generation=2, cause='offline', evidence='simulated')
    blocked, = actions(p)
    assert not blocked['can_grant'] and not blocked['candidates'] and blocked['next']
    assert [i['status'] for i in blocked['issues']] == ['offline', 'unregistered']
    authorize(p, row, 409, pool='other')
    send(p, 'register', **pool('unknown'))
    authorize(p, actions(p)[0], pool='unknown')
    assert not actions(p) and not calls(p)
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 备选、数量门槛、可选、后续阶段、故障和撤权复发均不误报或越权')


if __name__ == '__main__':
    exe, fixture = (Path(path).resolve(strict=True) for path in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('须启用断言并使用独立编译的合成执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    for scenario in (exercise, alternatives):
        trial(exe, fixture, digest, scenario)
