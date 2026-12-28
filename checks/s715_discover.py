"""Exercise repair assignment discovery through the role API on a disposable Pilot.

python -I -B -X utf8 checks/s715_discover.py WORKFLOW_EXE
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys
import time
from uuid import uuid4

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE))
from s4_web import trial
from s715_delegate import OTHER, WORKER, delegate, incident, online, setup, withdraw
from s715_roles import OBSERVER, REVIEWER, grant as observe, idle, waterline
from s77 import send
from s79_roles import role


def view(p, actor, want=200):
    before = waterline(p)
    if want == 200:
        result = p.view(actor)
    else:
        reply = p.call('team', dict(area='view'), actor=actor, want=want)
        assert reply['ok'] is False and 'result' not in reply
        result = None
    assert waterline(p) == before
    return result


def hidden(p, *actors):
    for actor in actors:
        assert 'repair_assignments' not in view(p, actor)


def assignment_from(worker_view, report):
    assignments = worker_view['repair_assignments']
    assert type(assignments) is list
    row, = assignments
    assert set(row) == {'id', 'generation', 'report', 'grant', 'verifier', 'until'}
    assert all(type(value) is int and value > 0 for value in row.values())
    assert (row['id'], row['generation'], row['report'], row['verifier']) == (1, 1, report, REVIEWER)
    assert int(time.time()) < row['until']
    return row


def assignment(p, report):
    row = assignment_from(view(p, WORKER), report)
    assert row['until'] == incident(p)['log'][-1]['until']
    return row


def actor_action(p, actor, actor_view, op, **fields):
    assert actor_view['actor'] == actor and type(actor_view['version']) is int
    return p.call(
        'team',
        dict(area='resource_center', request=str(uuid4()), expected=actor_view['version'],
             body=dict(op=op, **fields)),
        actor=actor,
    )['result']


def check(p):
    setup(p)
    role(p, OBSERVER)
    observe(p)
    hidden(p, WORKER, OTHER, REVIEWER, 1)

    delegate(p)
    first = assignment(p, report=1)
    hidden(p, OTHER, REVIEWER, 1)
    view(p, OBSERVER, want=409)
    p.action('pause')
    hidden(p, WORKER)
    p.action('resume')
    assert assignment(p, report=1) == first

    assert withdraw(p, first['grant'])['withdrawn'] is True
    hidden(p, WORKER)
    delegate(p)
    recalled = assignment(p, report=1)
    assert recalled['grant'] != first['grant']
    report = send(p, 'fault', pool='builder', generation=1, cause='offline',
                  evidence='same isolated outage reported again')
    assert report['id'] == recalled['id']
    hidden(p, WORKER)

    delegate(p)
    before_rotation = assignment(p, report=2)
    old_key = p.seats[WORKER]
    p.issue(WORKER)
    new_key = p.seats[WORKER]
    assert new_key != old_key
    p.seats[WORKER] = old_key
    try:
        view(p, WORKER, want=403)
    finally:
        p.seats[WORKER] = new_key
    hidden(p, WORKER)
    delegate(p)
    before_reviewer_rotation = assignment(p, report=2)
    assert before_reviewer_rotation['grant'] != before_rotation['grant']
    p.issue(REVIEWER)
    hidden(p, WORKER)

    delegate(p)
    before_restart = assignment(p, report=2)
    epoch = p.status()['team']['gateway']['epoch']
    p.action('stop')
    assert p.p.wait(20) == 0
    p.start()
    assert p.status()['team']['gateway']['epoch'] != epoch
    view(p, WORKER, want=403)
    for actor in (WORKER, REVIEWER, OTHER):
        p.issue(actor)
    hidden(p, WORKER, REVIEWER)

    # Both actors use only their own view for the original identifiers and version.
    delegate(p)
    hidden(p, OTHER, REVIEWER, 1)
    worker_view = p.view(WORKER)
    current = assignment_from(worker_view, report=2)
    assert current['grant'] != before_restart['grant']
    receipt = actor_action(
        p, WORKER, worker_view, 'submit_repair', id=current['id'], grant=current['grant'],
        evidence='isolated worker submits from own assignment view',
    )
    reviewer_view = p.view(REVIEWER)
    review, = reviewer_view['repair_checks']
    assert review['id'] == current['id'] and review['ticket'] == receipt['ticket']
    checked = actor_action(
        p, REVIEWER, reviewer_view, 'verify_repair', id=review['id'], ticket=review['ticket'],
        passed=True, evidence='isolated reviewer verifies from own assignment view',
    )
    assert checked['passed'] is True
    assert incident(p)['state'] == 'verified' and online(p)
    hidden(p, WORKER, REVIEWER)
    assert 'repair_checks' not in view(p, REVIEWER)
    idle(p)


def hidden_after_registration(p):
    setup(p)
    delegate(p)
    assignment(p, report=1)
    idle(p)
    p.action('new', title='隔离业务单', detail='只登记并检验委派隐藏')
    hidden(p, WORKER, OTHER, REVIEWER, 1)
    state = p.status()
    job, = state['items']
    gate = state['team']['gateway']['codex']
    assert job['state'] == 'queued' and job['run'] == 0
    assert not gate['enabled'] and gate['pending'] is None and gate['used'] == 0
    assert not any((p.path / 'runs').iterdir())


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    if not __debug__:
        cli.error('须启用断言')
    exe = cli.parse_args().exe.resolve(strict=True)
    print('host', sha256(exe.read_bytes()).hexdigest(), flush=True)
    with trial(exe) as pilot:
        check(pilot)
    print(json.dumps(dict(synthetic=True, scenario='repair_assignment_discovery',
                          jobs=0, channel_used=0, runs=0)), flush=True)
    with trial(exe) as pilot:
        hidden_after_registration(pilot)
    print(json.dumps(dict(synthetic=True, scenario='repair_assignment_hidden_with_job',
                          jobs=1, channel_used=0, runs=0)), flush=True)
