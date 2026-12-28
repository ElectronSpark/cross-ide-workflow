"""S7.15 isolated tests of affected count and concurrent repair scope.

python -I -B -X utf8 checks/s715_scope.py ABS_WORKFLOW [--expected-version X.Y.Z]
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import sys
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s715_delegate import OTHER, OTHER_REVIEWER, WORKER, delegate, incident, online, setup, withdraw
from s715_discover import actor_action, hidden, view
from s715_roles import OBSERVER, REVIEWER, event, grant as observe, idle, waterline
from s77 import need, pool, requires, send
from s79_roles import role


def no_dispatch(p, count):
    state = p.status()
    gate = state['team']['gateway']['codex']
    audit = state['team']['command_center']['audit']
    assert not state['busy'] and not state['issue'] and state['executor_seat']['state'] == 'free'
    assert len(state['items']) == count
    assert all(job['state'] == 'queued' and job['run'] == job['attempt'] == 0 for job in state['items'])
    assert not gate['enabled'] and not gate['remaining'] and gate['pending'] is None
    assert gate['used'] == gate['codex_used'] == gate['deepseek_used'] == 0
    assert audit['ok'] and not audit['operations'] and not any((p.path / 'runs').iterdir())
    return state


def affected_scope(p):
    send(p, 'register', **pool('builder'))
    p.action('new', title='依赖池原单', detail='private-work-fixture')
    p.action('new', title='无依赖原单', detail='单独登记')
    requires(p, 1, need('builder'))
    reported = send(p, 'fault', pool='builder', generation=1, cause='offline', evidence='private-fault-fixture')
    assert reported['id'] == 1
    assert incident(p)['jobs'] == [1]
    role(p, OBSERVER)
    observe(p)

    baseline = no_dispatch(p, 2)
    original = waterline(p)
    expected = dict(id=1, generation=1, report=1, state='open', online=False, affected=1)
    event(p, expected=expected)
    invalid_view = p.call('team', dict(area='view'), actor=OBSERVER, want=409)
    assert invalid_view['ok'] is False and 'result' not in invalid_view
    p.call('status', actor=OBSERVER, want=403)
    event(p, expected=expected)
    after = no_dispatch(p, 2)
    assert after['items'] == baseline['items'] and after['scheduler'] == baseline['scheduler']
    assert waterline(p) == original
    print(json.dumps(dict(synthetic=True, scenario='health_affected_count', jobs=2,
                          affected=1, observer_read_only=True, channel_used=0, runs=0)), flush=True)


def one_assignment(worker_view, actor, fault_id, grant, verifier):
    assert worker_view['actor'] == actor
    row, = worker_view['repair_assignments']
    assert set(row) == {'id', 'generation', 'report', 'grant', 'verifier', 'until'}
    assert (row['id'], row['grant'], row['verifier']) == (fault_id, grant, verifier)
    assert row['generation'] == row['report'] == 1
    return row


def own_rejected_action(p, actor, snapshot, op, **body):
    assert snapshot['actor'] == actor and type(snapshot['version']) is int
    reply = p.call('team', dict(area='resource_center', request=str(uuid4()),
                               expected=snapshot['version'], body=dict(op=op, **body)),
                   actor=actor, want=409)
    assert reply['ok'] is False and 'result' not in reply


def concurrent_scope(p):
    setup(p, second=True)
    role(p, OTHER_REVIEWER)
    p.issue(OTHER_REVIEWER)
    _, first = delegate(p, number=1, worker=WORKER, verifier=REVIEWER)
    _, second = delegate(p, number=2, worker=OTHER, verifier=OTHER_REVIEWER)
    assert first != second
    one_assignment(view(p, WORKER), WORKER, 1, first, REVIEWER)
    surviving = one_assignment(view(p, OTHER), OTHER, 2, second, OTHER_REVIEWER)
    hidden(p, 1, REVIEWER, OTHER_REVIEWER)
    for actor in (WORKER, OTHER, REVIEWER, OTHER_REVIEWER):
        assert 'repair_checks' not in p.view(actor)

    assert withdraw(p, first, number=1)['withdrawn'] is True
    hidden(p, WORKER)
    assert one_assignment(view(p, OTHER), OTHER, 2, second, OTHER_REVIEWER) == surviving
    assert incident(p, 1)['state'] == incident(p, 2)['state'] == 'open'
    assert not online(p, 'builder') and not online(p, 'control')

    own_rejected_action(p, WORKER, p.view(WORKER), 'submit_repair',
                        id=2, grant=second, evidence='isolated other worker denied')
    worker_view = p.view(OTHER)
    assignment = one_assignment(worker_view, OTHER, 2, second, OTHER_REVIEWER)
    submitted = actor_action(p, OTHER, worker_view, 'submit_repair',
                             id=assignment['id'], grant=assignment['grant'],
                             evidence='isolated surviving assignment')
    assert submitted['id'] == 2 and submitted['verifier'] == OTHER_REVIEWER
    wrong_reviewer = p.view(REVIEWER)
    assert 'repair_checks' not in wrong_reviewer
    own_rejected_action(p, REVIEWER, wrong_reviewer, 'verify_repair', id=submitted['id'],
                        ticket=submitted['ticket'], passed=True, evidence='isolated other verifier denied')
    reviewer_view = p.view(OTHER_REVIEWER)
    review, = reviewer_view['repair_checks']
    assert review['id'] == submitted['id'] and review['ticket'] == submitted['ticket']
    verified = actor_action(p, OTHER_REVIEWER, reviewer_view, 'verify_repair',
                            id=review['id'], ticket=review['ticket'], passed=True,
                            evidence='isolated surviving independent verification')
    assert verified['passed'] is True

    hidden(p, WORKER, OTHER, REVIEWER, OTHER_REVIEWER)
    assert 'repair_checks' not in p.view(OTHER_REVIEWER)
    assert incident(p, 1)['state'] == 'open' and not online(p, 'builder')
    assert incident(p, 2)['state'] == 'verified' and online(p, 'control')
    idle(p)
    print(json.dumps(dict(synthetic=True, scenario='parallel_repair_scope', jobs=0,
                          withdrawn=1, verified=2, channel_used=0, runs=0)), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('--expected-version', default='5.47.0', metavar='X.Y.Z')
    args = parser.parse_args()
    if not __debug__ or not args.exe.is_absolute():
        parser.error('须启用断言并指定受信宿主绝对路径')
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version):
        parser.error('--expected-version must be X.Y.Z')
    try:
        exe = args.exe.resolve(strict=True)
        digest = sha256(exe.read_bytes()).hexdigest()
        for scenario in (affected_scope, concurrent_scope):
            with trial(exe) as p:
                state = p.status()
                assert state['mode'] == 'pilot' and state['pid'] == p.p.pid
                assert state['version'] == args.expected_version and state['build'] == digest[:12]
                scenario(p)
                p.action('stop')
                assert p.p.wait(15) == 0
        assert sha256(exe.read_bytes()).hexdigest() == digest
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.15 scope 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
