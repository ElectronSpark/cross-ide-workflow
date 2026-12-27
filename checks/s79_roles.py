"""S7.9 #53 复验指派、未签决定和旧版拒读。仅运行两个程序的临时 pilot。

python -I -B -X utf8 checks/s79_roles.py OLD_EXE NEW_EXE
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rollout_drill import offline, refuse_downgrade, stop
from s4_web import trial
from s4b_web import request
from s77 import model, pool, send


def role(p, actor, active=True, groups=('checks',)):
    p.team(1, 'inbox_role', role=actor, active=active, groups=list(groups))


def fault(p):
    send(p, 'register', **pool('builder'))
    send(p, 'fault', pool='builder', generation=1, cause='offline', evidence='synthetic outage')


def incident(p):
    row, = model(p)['incidents']
    assert row['id'] == 1 and row['pool'] == 'builder'
    return row


def repair(p, actor=4, want=200, note='original repair'):
    return send(p, 'repair', want, id=1, verifier=actor, evidence=note)


def verify(p, ticket, want=409, actor=4):
    # 始终使用新请求和最新版本。拒绝必须针对票本身，不靠过期页面拦截。
    return send(p, 'verify_repair', want, actor=actor, id=1, ticket=ticket,
                passed=True, evidence='synthetic independent check')


def legacy(old, new):
    with trial(old) as p:
        fault(p)
        role(p, 4)
        p.issue(4)
        repair(p)
        p.issue(4)
        inherited, = p.view(4)['repair_checks']
        assert inherited['id'] == 1
        role(p, 4, active=False)
        assert p.view(4)['repair_checks'] == [inherited]
        p.action('pause')
        head = stop(p, [], p.status()['version'], 0)
        assert offline(p, new)['head'] == head
        p.exe = new
        p.start()
        p.call('team', {'area': 'view'}, actor=4, want=403)
        role(p, 4)
        p.issue(4)
        assert not p.view(4).get('repair_checks')
        send(p, 'verify_repair', 409, actor=4, id=1, passed=True, evidence='unbound legacy check')
        assert not model(p)['pools'][0]['online']
        p.action('resume')
        fresh = repair(p, note='explicit replacement after upgrade')
        verify(p, fresh['ticket'], 200)
        assert incident(p)['state'] == 'verified'
        assert not any((p.path / 'runs').iterdir())
        p.action('stop')
        assert p.p.wait(15) == 0
    print('旧版同岗继承已复现，升级后缺票不可用，显式补位通过')


def check_floor(p, head, required):
    records = p.path / 'backups' / f'snapshot-{head}' / 'records'
    registry = False
    for _, payload in json.loads(records.read_bytes())['entries']:
        changes = {(bucket, key): bytes(value) for bucket, key, value in json.loads(payload)}
        if ('office', 'seat_registry') in changes:
            registry = True
            assert ('office', 'v1') in changes
        if ('office', 'v1') in changes:
            office = json.loads(changes['office', 'v1'])
            assert ('serial_s79' in office) == registry
        assert not any(key.encode() in data for key in p.seats.values() for data in changes.values())
    assert registry == required


def decisions(p):
    plan = dict(question='pilot', candidate='draft', options=['A'], voters=[2], required=[2],
                threshold=1, blind=3, operator=4, deadline=int(time.time()) + 3600, depth=1, budget=1)
    for number in (1, 2):
        p.team(1, 'decision_open', **plan)
        p.team(2, 'decision_vote', id=number, revision=1, choice='A', evidence='vote')
        for actor in (3, 4):
            p.team(actor, 'decision_check', id=number, revision=1, clean=True)
            p.team(actor, 'decision_review', id=number, revision=1, result='pass',
                   evidence=f'check {number} by seat {actor}')
    p.team(1, 'decision_accept', id=1, revision=1)
    signed, pending = p.view(1)['decisions']['decisions']
    assert signed['gate'] == 'accepted' and pending['gate'] == 'passed'
    p.issue(3)
    first, second = p.view(1)['decisions']['decisions']
    assert first == signed and second['gate'] == 'returned' and second['lost_roles'] == [3]
    assert second['reviews'] == pending['reviews'] and second['accepted'] is None
    assert not p.view(3)['decisions']['decisions']
    p.team(1, 'decision_accept', 409, id=2, revision=1)
    p.team(1, 'decision_revise', id=2, revision=1, candidate='replacement', blind=5, operator=6)
    first, revised = p.view(1)['decisions']['decisions']
    assert first == signed and revised['revision'] == 2 and revised['history'][0]['lost_roles'] == [3]
    print('签认前换证使未签票退回，保留已签原件与旧版意见')


def losses(p):
    fault(p)
    p.issue(4)
    repair(p, want=409)  # 未登记
    role(p, 4)
    repair(p, want=409)  # 登记前的临时凭据
    role(p, 5)
    repair(p, 5, 409)  # 未发证
    for actor in (2, 3, 6):
        role(p, actor)
    for actor in range(2, 7):
        p.issue(actor)
    seen = set()
    for event in ('issue', 'revoke', 'observe', 'inactive', 'leave'):
        cmd = request(p, 'resource_center', 'repair', id=1, verifier=4, evidence='recheck ' + event)
        ticket = p.call('team', cmd)['result']['ticket']
        assert type(ticket) is int and ticket > 0 and ticket not in seen
        for stale in seen:
            verify(p, stale)
        seen.add(ticket)
        assert not p.view(5).get('repair_checks')
        verify(p, ticket, actor=5)
        verify(p, ticket, actor=1)
        if event != 'issue':  # 首次在取件前轮换，其余在读到原件后失权。
            role(p, 4, groups=('checks', 'extra'))
            role(p, 5, groups=('other',))
            row, = p.view(4)['repair_checks']
            assert row['id'] == 1 and row['ticket'] == ticket
        old = incident(p)['log']
        if event in ('issue', 'revoke', 'observe'):
            replacement = p.call('seat', dict(op=event, actor=4))
            p.call('team', {'area': 'view'}, actor=4, want=403)
            if event == 'observe':
                p.seats[4] = replacement['seat']
                p.call('team', {'area': 'view'}, actor=4, want=409)
            if event == 'issue':
                p.seats[4] = replacement['seat']
            else:
                repair(p, want=409)
                p.issue(4)
        else:
            role(p, 4, active=event != 'inactive', groups=())
            verify(p, ticket)
            role(p, 4)
            repair(p, want=409)
            p.issue(4)
        assert not p.view(4).get('repair_checks')
        verify(p, ticket)
        assert p.call('team', cmd)['result'] == {'replay': True}
        assert not p.view(4).get('repair_checks')
        current = incident(p)
        assert current['state'] == 'open' and not model(p)['pools'][0]['online']
        assert current['log'][:len(old)] == old and len(current['log']) > len(old)
        repair(p, want=409, note=' ')
        print(event, '失权留痕，重新启用及重放原指派均未恢复旧票')
    current = repair(p, note='explicit handoff before stop')['ticket']
    assert current not in seen
    return current


def exercise(old, new):
    with trial(new) as p:
        p.action('pause')
        version = p.status()['version']
        p.issue(8)  # 无登记、无历史，不能仅因发临时凭据就拒绝旧版。
        head = stop(p, [], version, 0)
        check_floor(p, head, False)
        assert offline(p, old)['head'] == head
        p.start()
        p.action('resume')
        pending = losses(p)
        decisions(p)
        history = p.view(1)['decisions']['decisions']
        assert p.view(4)['repair_checks'][0]['ticket'] == pending
        p.action('pause')
        head = stop(p, [], version, head)
        check_floor(p, head, True)
        refuse_downgrade(p, old, '旧版不应忽略复验授权和失权')
        p.start()
        assert p.status()['paused'] and p.view(1)['decisions']['decisions'] == history
        p.call('team', {'area': 'view'}, actor=4, want=403)
        p.issue(4)
        assert not p.view(4).get('repair_checks')
        verify(p, pending)
        p.action('resume')
        current = repair(p, note='explicit handoff after restart')['ticket']
        assert current != pending
        verify(p, pending)
        command = request(p, 'resource_center', 'verify_repair', id=1, passed=True,
                          ticket=current, evidence='verified following handoff')
        assert p.call('team', command, actor=4)['result']['passed']
        accepted = incident(p)
        assert accepted['state'] == 'verified' and model(p)['pools'][0]['online']
        assert p.call('team', command, actor=4)['result'] == {'replay': True}
        verify(p, current)
        p.issue(4)
        assert incident(p) == accepted and not p.view(4).get('repair_checks')
        assert not any((p.path / 'runs').iterdir())
        p.action('pause')
        check_floor(p, stop(p, [], version, head), True)
    print('旧版拒读且水位未变，冷启后显式补位，复验仅生效一次，执行器启动零次')


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('old', type=Path)
    cli.add_argument('new', type=Path)
    args = cli.parse_args()
    if not __debug__ or not all(p.is_absolute() and p.is_file() for p in (args.old, args.new)):
        cli.error('须启用断言并指定两个宿主程序绝对路径')
    old_digest, new_digest = (sha256(p.read_bytes()).hexdigest() for p in (args.old, args.new))
    assert old_digest != new_digest
    print('old', old_digest, 'new', new_digest)
    legacy(args.old, args.new)
    exercise(args.old, args.new)
