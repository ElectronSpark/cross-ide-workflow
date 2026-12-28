"""Check fault-scoped observers and independent review on a new Pilot.

python -I -B -X utf8 checks/s715_roles.py WORKFLOW_EXE
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys
import time

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE))
from s4_web import trial
from s7_native import native
from s77 import model, pool, send
from s79_roles import fault, repair, role, verify


OBSERVER = 30
REVIEWER = 4


def waterline(p):
    revision = p.status()['revision']
    anchor = json.loads((p.path / 'ledger' / 'active').read_bytes())
    assert anchor['pending'] is None
    return revision, anchor['head']


def event(p, actor=OBSERVER, incident=1, *, expected=None, want=200):
    before = waterline(p)
    reply = p.call('team', dict(area='health_query', body=dict(id=incident)), actor=actor, want=want)
    assert waterline(p) == before
    if want == 200:
        assert reply == dict(ok=True, result=expected)
        assert all(type(reply['result'][name]) is type(value) for name, value in expected.items())
    else:
        assert reply['ok'] is False and 'result' not in reply


def grant(p, want=200):
    before = waterline(p)
    reply = p.call('seat', dict(op='observe_health', actor=OBSERVER, guard=1), want=want)
    if want == 200:
        p.seats[OBSERVER] = reply['seat']
    else:
        assert reply['ok'] is False and 'seat' not in reply and waterline(p) == before


def old_key_denied(p, old):
    current = p.seats[OBSERVER]
    assert current != old
    p.seats[OBSERVER] = old
    try:
        event(p, want=403)
    finally:
        p.seats[OBSERVER] = current


def idle(p):
    state = p.status()
    gate = native(state)
    assert state['mode'] == 'pilot' and state['pid'] == p.p.pid and not state['issue']
    assert state['items'] == [] and not state['busy'] and state['executor_seat']['state'] == 'free'
    assert not gate['enabled'] and not gate['remaining'] and gate['pending'] is None
    assert gate['used'] == gate['codex_used'] == gate['deepseek_used'] == 0
    assert not any((p.path / 'runs').iterdir())
    center = state['team']['resource_center']
    assert not center['grants'] and not center['leases']
    return center


def check(p):
    idle(p)
    fault(p)
    send(p, 'register', **pool('control'))
    other = send(p, 'fault', pool='control', generation=1, cause='offline', evidence='second isolated fault')['id']
    assert other == 2
    grant(p, 400)
    role(p, OBSERVER)
    role(p, REVIEWER)
    p.action('pause')
    grant(p, 400)
    p.action('resume')
    p.issue(REVIEWER)
    role(p, 31)
    p.seats[31] = p.call('seat', dict(op='observe', actor=31))['seat']

    first = dict(id=1, generation=1, report=1, state='open', online=False, affected=0)
    grant(p)
    event(p, expected=first)
    event(p, incident=other, want=409)
    for actor in (1, REVIEWER, 31):
        event(p, actor=actor, want=409)

    previous = p.seats[OBSERVER]
    grant(p)
    old_key_denied(p, previous)
    event(p, expected=first)
    role(p, OBSERVER, groups=())
    event(p, want=409)
    role(p, OBSERVER)
    event(p, want=409)

    grant(p)
    event(p, expected=first)
    same = send(p, 'fault', pool='builder', generation=1, cause='offline', evidence='same isolated fault again')
    assert same['id'] == 1
    second = dict(first, report=2)
    event(p, want=409)
    grant(p)
    event(p, expected=second)
    p.action('stop')
    assert p.p.wait(20) == 0
    p.start()
    event(p, want=403)

    p.issue(REVIEWER)
    grant(p)
    event(p, expected=second)
    note = p.team(1, 'inbox_send', mode='each', roles=[OBSERVER], summary='isolated notice',
                  material='isolated body', until=int(time.time()) + 300)
    repair(p, actor=OBSERVER, want=409)
    ticket = repair(p, actor=REVIEWER)['ticket']
    assigned, = p.view(REVIEWER)['repair_checks']
    assert assigned['id'] == 1 and assigned['ticket'] == ticket
    event(p, expected=dict(second, state='verifying'))

    before = waterline(p)
    p.call('team', dict(area='view'), actor=OBSERVER, want=409)
    p.team(OBSERVER, 'inbox_take', 409, id=note['id'])
    send(p, 'fault', 409, actor=OBSERVER, pool='builder', generation=1, cause='offline', evidence='cannot report')
    send(p, 'repair', 409, actor=OBSERVER, id=1, verifier=REVIEWER, evidence='cannot assign')
    verify(p, ticket, actor=OBSERVER)
    assert waterline(p) == before
    assert p.view(REVIEWER)['repair_checks'] == [assigned]

    p.call('seat', dict(op='revoke', actor=OBSERVER))
    event(p, want=403)
    assert p.view(REVIEWER)['repair_checks'] == [assigned]
    assert verify(p, ticket, want=200, actor=REVIEWER)['passed']
    verify(p, ticket, actor=REVIEWER)
    center = idle(p)
    pools = {row['name']: row['online'] for row in center['pools']}
    assert pools == {'builder': True, 'control': False}
    incidents = {row['id']: row for row in center['incidents']}
    assert set(incidents) == {1, 2}
    assert incidents[1]['state'] == 'verified' and incidents[2]['state'] == 'open'
    assert sum(entry['op'] == 'reported' for entry in incidents[1]['log']) == 2
    assert sum(entry['op'] == 'verify' for entry in incidents[1]['log']) == 1
    print(json.dumps(dict(synthetic=True, incident=1, reports=2, verified=1,
                          observer_revoked=True, jobs=0, channel_used=0, runs=0)), flush=True)


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    if not __debug__:
        cli.error('须启用断言')
    exe = cli.parse_args().exe.resolve(strict=True)
    print('host', sha256(exe.read_bytes()).hexdigest(), flush=True)
    with trial(exe) as pilot:
        check(pilot)
