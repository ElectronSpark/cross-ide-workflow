"""Exercise repair assignment discovery through the role API on a disposable Pilot.

python -I -B -X utf8 checks/s715_discover.py WORKFLOW_EXE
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
from s715_delegate import OTHER, WORKER, delegate, incident, online, setup, submit, withdraw
from s715_roles import OBSERVER, REVIEWER, grant as observe, idle, waterline
from s77 import send
from s79_roles import role, verify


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


def assignment(p, report):
    assignments = view(p, WORKER)['repair_assignments']
    assert type(assignments) is list
    row, = assignments
    assert set(row) == {'id', 'generation', 'report', 'grant', 'verifier', 'until'}
    assert all(type(value) is int and value > 0 for value in row.values())
    assert (row['id'], row['generation'], row['report'], row['verifier']) == (1, 1, report, REVIEWER)
    assert int(time.time()) < row['until'] == incident(p)['log'][-1]['until']
    return row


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

    # Each actor uses the identifier from its own view.
    delegate(p)
    current = assignment(p, report=2)
    assert current['grant'] != before_restart['grant']
    hidden(p, OTHER, REVIEWER, 1)
    _, receipt = submit(p, current['grant'], number=current['id'])
    hidden(p, WORKER, OTHER)
    assert incident(p)['state'] == 'verifying' and not online(p)
    review, = view(p, REVIEWER)['repair_checks']
    assert review['id'] == current['id'] and review['ticket'] == receipt
    assert verify(p, review['ticket'], want=200, actor=REVIEWER)['passed'] is True
    assert incident(p)['state'] == 'verified' and online(p)
    hidden(p, WORKER, REVIEWER)
    assert 'repair_checks' not in view(p, REVIEWER)
    idle(p)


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
