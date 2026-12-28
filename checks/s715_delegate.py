"""Exercise delegated repair, independent verification and expiry on disposable Pilots.

python -I -B -X utf8 checks/s715_delegate.py WORKFLOW_EXE [--previous TRUSTED_5_45_0_EXE]
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE))
from rollout_drill import offline
from s4_web import trial
from s4b_web import request
from s715_roles import OBSERVER, REVIEWER, event, grant as observe, idle, waterline
from s7_native import native
from s77 import model, pool, send
from s79_roles import fault, repair, role, verify


WORKER = 5
OTHER = 6
OTHER_REVIEWER = 7


def setup(p, *, second=False):
    idle(p)
    fault(p)
    if second:
        send(p, 'register', **pool('control'))
        other = send(p, 'fault', pool='control', generation=1, cause='offline', evidence='distinct fault')
        assert other['id'] == 2
    for actor in (REVIEWER, WORKER, OTHER):
        role(p, actor)
        p.issue(actor)


def incident(p, number=1):
    row, = [item for item in model(p)['incidents'] if item['id'] == number]
    return row


def online(p, name='builder'):
    row, = [item for item in model(p)['pools'] if item['name'] == name]
    return row['online']


def delegate(p, *, number=1, worker=WORKER, verifier=REVIEWER, actor=1, want=200):
    cmd = request(p, 'resource_center', 'delegate_repair', id=number, worker=worker,
                  verifier=verifier, evidence='isolated repair mandate')
    reply = p.call('team', cmd, actor=actor, want=want)
    if want != 200:
        assert reply['ok'] is False and 'result' not in reply
        return None
    accepted = reply['result']
    ticket = accepted['grant']
    assert type(ticket) is int and ticket > 0
    assert accepted == dict(id=number, grant=ticket, worker=worker, verifier=verifier)
    return cmd, ticket


def submit(p, ticket, *, number=1, actor=WORKER, want=200, **extra):
    cmd = request(p, 'resource_center', 'submit_repair', id=number, grant=ticket,
                  evidence='isolated repair evidence', **extra)
    reply = p.call('team', cmd, actor=actor, want=want)
    if want != 200:
        assert reply['ok'] is False and 'result' not in reply
        return None
    result = reply['result']
    assert result['id'] == number and result['verifier'] == REVIEWER
    assert type(result['ticket']) is int and result['ticket'] > 0
    return cmd, result['ticket']


def withdraw(p, ticket, *, number=1, actor=1, want=200):
    return send(p, 'withdraw_repair', want, actor=actor, id=number, grant=ticket,
                evidence='isolated withdrawal')


def replay(p, cmd, actor):
    before = waterline(p)
    assert p.call('team', cmd, actor=actor)['result'] == {'replay': True}
    assert waterline(p) == before


def assigned(p, ticket):
    row, = p.view(REVIEWER)['repair_checks']
    assert row['id'] == 1 and row['ticket'] == ticket
    assert not p.view(WORKER).get('repair_checks') and not p.view(OTHER).get('repair_checks')
    assert incident(p)['state'] == 'verifying' and not online(p)


def permissions(p):
    setup(p, second=True)
    role(p, OBSERVER)
    observe(p)
    first = dict(id=1, generation=1, report=1, state='open', online=False, affected=0)
    event(p, expected=first)

    delegate(p, verifier=WORKER, want=409)
    delegate(p, actor=WORKER, want=409)
    delegate(p, actor=OBSERVER, want=409)
    opened, old_ticket = delegate(p)
    replay(p, opened, 1)
    _, ticket = delegate(p)
    assert ticket != old_ticket
    before = incident(p)
    replay(p, opened, 1)
    submit(p, old_ticket, want=409)
    submit(p, ticket, actor=1, want=409)
    submit(p, ticket, actor=REVIEWER, want=409)
    submit(p, ticket, actor=OTHER, want=409)
    submit(p, ticket, actor=OBSERVER, want=409)
    submit(p, ticket, number=2, want=409)
    submit(p, ticket + 1, want=409)
    submit(p, ticket, verifier=OTHER, want=409)
    withdraw(p, ticket, actor=WORKER, want=409)
    assert incident(p) == before and not online(p)

    submission, proof = submit(p, ticket)
    assigned(p, proof)
    event(p, expected=dict(first, state='verifying'))
    replay(p, submission, WORKER)
    submit(p, ticket, want=409)
    assigned(p, proof)
    for actor in (1, WORKER, OTHER, OBSERVER):
        verify(p, proof, actor=actor)

    outcome = send(p, 'verify_repair', actor=REVIEWER, id=1, ticket=proof,
                   passed=False, evidence='isolated regression still fails')
    assert outcome['passed'] is False and incident(p)['state'] == 'open' and not online(p)
    returned = incident(p)
    submit(p, ticket, want=409)
    assert incident(p) == returned and not online(p)
    # The fault is open again, so state alone cannot explain refusal of this legacy route.
    repair(p, actor=WORKER, want=409)
    delegate(p, worker=OTHER, verifier=WORKER, want=409)
    _, fresh = delegate(p)
    assert fresh != ticket
    _, verified = submit(p, fresh)
    assert verified != proof
    assigned(p, verified)
    verify(p, proof)
    final = request(p, 'resource_center', 'verify_repair', id=1, ticket=verified,
                    passed=True, evidence='isolated independent verification')
    assert p.call('team', final, actor=REVIEWER)['result']['passed'] is True
    replay(p, final, REVIEWER)
    assert incident(p)['state'] == 'verified' and online(p)
    assert incident(p, 2)['state'] == 'open' and not online(p, 'control')
    event(p, expected=dict(first, state='verified', online=True))
    idle(p)


def withdrawals(p):
    setup(p)
    _, first = delegate(p)
    withdraw(p, first + 1, want=409)
    withdraw(p, first)
    submit(p, first, want=409)
    _, second = delegate(p)
    assert second != first
    same = send(p, 'fault', pool='builder', generation=1, cause='offline', evidence='same source reported again')
    assert same['id'] == 1
    submit(p, second, want=409)

    p.action('pause')
    delegate(p, want=409)
    p.action('resume')
    _, third = delegate(p)
    assert third not in (first, second)
    p.action('pause')
    submit(p, third, want=409)
    withdraw(p, third)
    p.action('resume')
    submit(p, third, want=409)
    _, fourth = delegate(p)
    assert fourth not in (first, second, third)
    assert not online(p)
    idle(p)


def generations(p):
    setup(p, second=True)
    original, old = delegate(p)
    epoch = p.status()['team']['gateway']['epoch']
    p.action('stop')
    assert p.p.wait(20) == 0
    p.start()
    assert p.status()['team']['gateway']['epoch'] != epoch
    submit(p, old, want=403)
    replay(p, original, 1)
    for actor in (REVIEWER, WORKER, OTHER):
        p.issue(actor)
    submit(p, old, want=409)

    _, worker_scope = delegate(p)
    role(p, OTHER_REVIEWER)
    p.issue(OTHER_REVIEWER)
    _, reviewer_scope = delegate(p, number=2, worker=OTHER, verifier=OTHER_REVIEWER)
    assert len({old, worker_scope, reviewer_scope}) == 3
    old_key = p.seats[WORKER]
    p.issue(WORKER)
    fresh_key = p.seats[WORKER]
    assert fresh_key != old_key
    p.seats[WORKER] = old_key
    try:
        submit(p, worker_scope, want=403)
    finally:
        p.seats[WORKER] = fresh_key
    submit(p, worker_scope, want=409)
    p.issue(OTHER_REVIEWER)
    submit(p, reviewer_scope, number=2, actor=OTHER, want=409)
    assert not online(p) and not online(p, 'control')
    idle(p)


JOB = dict(title='isolated queued work', detail='one synthetic job with no dispatch permission')


def queued_without_dispatch(p):
    state = p.status()
    job, = state['items']
    assert all(job[key] == value for key, value in JOB.items())
    assert job['id'] == 1 and job['state'] == 'queued' and job['attempt'] == job['run'] == 0
    assert state['mode'] == 'pilot' and state['pid'] == p.p.pid and not state['issue']
    assert not state['busy'] and state['executor_seat']['state'] == 'free'
    gate = native(state)
    assert not gate['enabled'] and not gate['remaining'] and gate['pending'] is None
    assert gate['used'] == gate['codex_used'] == gate['deepseek_used'] == 0
    center = state['team']['resource_center']
    assert not center['grants'] and not center['leases']
    assert not any((p.path / 'runs').iterdir())
    return job


def withdraw_with_job(p):
    setup(p)
    _, grant = delegate(p)
    p.action('new', **JOB)
    job = queued_without_dispatch(p)
    before = incident(p)
    delegate(p, want=409)
    submit(p, grant, want=409)
    assert incident(p) == before and not online(p)
    assert withdraw(p, grant) == dict(id=1, grant=grant, withdrawn=True)
    after = incident(p)
    assert after['state'] == 'open' and after['log'][:-1] == before['log']
    assert after['log'][-1]['op'] == 'withdraw_repair' and after['log'][-1]['grant'] == grant
    delegate(p, want=409)
    assert incident(p) == after and not online(p)
    assert queued_without_dispatch(p) == job


def verify_with_job(p):
    setup(p, second=True)
    _, grant = delegate(p)
    _, ticket = submit(p, grant)
    assigned(p, ticket)
    p.action('new', **JOB)
    job = queued_without_dispatch(p)
    before = incident(p)
    verify(p, ticket)
    assert incident(p) == before
    assigned(p, ticket)

    legacy = send(p, 'repair', id=2, verifier=REVIEWER, evidence='ordinary isolated repair')
    assert legacy['id'] == 2 and legacy['verifier'] == REVIEWER and legacy['ticket'] != ticket
    checked = send(p, 'verify_repair', actor=REVIEWER, id=2, ticket=legacy['ticket'],
                   passed=True, evidence='ordinary isolated independent verification')
    assert checked['passed'] is True and incident(p, 2)['state'] == 'verified' and online(p, 'control')
    assert incident(p) == before and not online(p)
    assert queued_without_dispatch(p) == job


def downgrade(p, previous):
    setup(p)
    original, grant = delegate(p)
    before_incident = incident(p)
    assert before_incident['log'][-1]['grant'] == grant
    epoch = p.status()['team']['gateway']['epoch']
    p.action('stop')
    assert p.p.wait(20) == 0
    before = offline(p, p.exe)
    active = p.path / 'ledger' / 'active'
    witness = active.read_bytes()
    probe = subprocess.run([previous, 'status', p.path], cwd=p.work, capture_output=True, timeout=15)
    assert probe.returncode != 0 and b'InvalidData' in probe.stderr and b'Busy' not in probe.stderr
    assert active.read_bytes() == witness and offline(p, p.exe) == before

    p.start()
    assert p.status()['team']['gateway']['epoch'] != epoch
    assert incident(p) == before_incident and not online(p)
    submit(p, grant, want=403)
    replay(p, original, 1)
    for actor in (REVIEWER, WORKER):
        p.issue(actor)
    submit(p, grant, want=409)
    assert incident(p) == before_incident and not online(p)
    idle(p)


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    cli.add_argument('--previous', type=Path, help='trusted 5.45.0 executable at an absolute path')
    if not __debug__:
        cli.error('须启用断言')
    args = cli.parse_args()
    exe = args.exe.resolve(strict=True)
    previous = args.previous
    if previous is not None:
        if not previous.is_absolute() or not previous.is_file() or previous.samefile(exe):
            cli.error('--previous 须为不同于待测宿主的可信 5.45.0 程序绝对路径')
        previous = previous.resolve(strict=True)
    print('host', sha256(exe.read_bytes()).hexdigest(), flush=True)
    for scenario, jobs in ((permissions, 0), (withdrawals, 0), (generations, 0),
                           (withdraw_with_job, 1), (verify_with_job, 1)):
        with trial(exe) as pilot:
            scenario(pilot)
        print(json.dumps(dict(synthetic=True, scenario=scenario.__name__, jobs=jobs,
                              channel_used=0, runs=0)), flush=True)
    if previous is not None:
        with trial(exe) as pilot:
            downgrade(pilot, previous)
        print(json.dumps(dict(synthetic=True, scenario='downgrade', previous='5.45.0',
                              jobs=0, channel_used=0, runs=0)), flush=True)
