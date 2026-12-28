"""S7.18a repair actors reconcile original envelopes on disposable Pilot hosts.

python -I -B -X utf8 checks/s718_receipt.py ABS_WORKFLOW [--baseline ABS_5_47_0] [--expected-version X.Y.Z]
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
from subprocess import CalledProcessError
import sys
import time
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from rollout_drill import offline
from s4_web import trial
from s714_handoff import raw_team
from s715_delegate import OTHER, WORKER, delegate, incident, online, setup
from s715_discover import assignment_from
from s715_roles import REVIEWER, idle, waterline


def envelope(role_view, op, *, request=None, **fields):
    assert type(role_view['version']) is int
    return dict(area='resource_center', request=request or str(uuid4()),
                expected=role_view['version'], body=dict(op=op, **fields))


def submission(p):
    view = p.view(WORKER)
    row = assignment_from(view, report=1)
    return envelope(view, 'submit_repair', id=row['id'], grant=row['grant'],
                    evidence='synthetic worker evidence remains private')


def review_command(p, passed, request=None):
    view = p.view(REVIEWER)
    row, = view['repair_checks']
    return envelope(view, 'verify_repair', request=request, id=row['id'], ticket=row['ticket'],
                    passed=passed, evidence='synthetic verifier evidence remains private')


def lookup(p, actor, original, *, found=None, accepted=None, want=200):
    before = waterline(p)
    reply = p.call('team', dict(area='receipt_query', body=original), actor=actor, want=want)
    if want == 200:
        assert reply == dict(ok=True, result=dict(request=original['request'], found=found, accepted=accepted))
    else:
        assert reply['ok'] is False and 'result' not in reply
    assert waterline(p) == before


def drop_and_wait(p, actor, original, state):
    raw_team(p, original, actor=actor, disconnect=True)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if incident(p)['state'] == state:
            return
        time.sleep(.08)
    raise AssertionError('no durable incident transition after original send')


def ask_with_key(p, actor, key, original, want):
    current = p.seats[actor]
    p.seats[actor] = key
    try:
        lookup(p, actor, original, want=want)
    finally:
        p.seats[actor] = current


def worker_case(p):
    setup(p)
    delegate(p)
    original = submission(p)
    unknown = dict(original, request=str(uuid4()))
    lookup(p, WORKER, unknown, found=False, accepted=None)
    # The grant and actor are valid. Only the optimistic business version is stale.
    rejected = dict(unknown, expected=unknown['expected'] - 1)
    denied = p.call('team', rejected, actor=WORKER, want=409)
    assert '版本冲突' in denied['error']
    lookup(p, WORKER, rejected, found=True, accepted=False)
    drop_and_wait(p, WORKER, original, 'verifying')
    lookup(p, WORKER, original, found=True, accepted=True)
    lookup(p, OTHER, original, found=False, accepted=None)
    p.seats[OTHER] = p.call('seat', dict(op='observe', actor=OTHER))['seat']
    lookup(p, OTHER, original, want=409)
    lookup(p, WORKER, dict(original, body=dict(original['body'], evidence='different')), want=409)
    lookup(p, WORKER, dict(original, area='inbox', body=dict(op='inbox_take', id=1)), want=409)

    # The same request number is scoped per actor. Declining the repair is a
    # successful verification operation, so its receipt must report accepted=true.
    returned = review_command(p, False, request=original['request'])
    assert p.call('team', returned, actor=REVIEWER)['result']['passed'] is False
    assert incident(p)['state'] == 'open' and not online(p)
    lookup(p, REVIEWER, returned, found=True, accepted=True)
    lookup(p, WORKER, original, found=True, accepted=True)
    lookup(p, WORKER, returned, want=409)
    lookup(p, REVIEWER, original, want=409)

    key = p.seats[WORKER]
    p.issue(WORKER)
    ask_with_key(p, WORKER, key, original, 403)
    lookup(p, WORKER, original, want=409)

    delegate(p)
    followup = submission(p)
    assert followup['request'] != original['request'] and followup['body']['grant'] != original['body']['grant']
    assert p.call('team', followup, actor=WORKER)['result']['ticket'] > 0
    verification = review_command(p, True)
    assert p.call('team', verification, actor=REVIEWER)['result']['passed'] is True
    lookup(p, WORKER, followup, found=True, accepted=True)
    lookup(p, REVIEWER, verification, found=True, accepted=True)
    assert incident(p)['state'] == 'verified' and online(p)
    idle(p)


def reviewer_case(p):
    setup(p)
    delegate(p)
    p.call('team', submission(p), actor=WORKER)
    original = review_command(p, True)
    key_before = p.seats[REVIEWER]
    lookup(p, REVIEWER, dict(original, request=str(uuid4())), found=False, accepted=None)
    drop_and_wait(p, REVIEWER, original, 'verified')
    lookup(p, REVIEWER, original, found=True, accepted=True)
    lookup(p, WORKER, original, found=False, accepted=None)
    lookup(p, REVIEWER, dict(original, body=dict(original['body'], passed=False)), want=409)
    assert online(p)
    pre = incident(p)
    before = p.p
    p.action('stop')
    assert before.wait(15) == 0
    p.start()
    assert p.p.pid != before.pid and incident(p) == pre
    ask_with_key(p, REVIEWER, key_before, original, 403)
    p.issue(REVIEWER)
    lookup(p, REVIEWER, original, want=409)
    assert incident(p) == pre
    idle(p)


def baseline_case(p):
    setup(p)
    delegate(p)
    original = submission(p)
    drop_and_wait(p, WORKER, original, 'verifying')
    lookup(p, WORKER, original, want=409)
    before = waterline(p)
    legacy = p.call('team', dict(area='receipt', request=original['request']), actor=WORKER)
    assert legacy == dict(ok=True, result=dict(actor=WORKER, request=original['request'],
                                               found=True, accepted=True))
    p.call('team', dict(area='receipt', request=original['request'], body=original), actor=WORKER, want=409)
    lookup(p, WORKER, dict(original, body=dict(original['body'], evidence='different')), want=409)
    assert waterline(p) == before
    idle(p)


def offline_previous_reader(p, current_digest, previous, previous_digest, *, current_version):
    assert sha256(p.exe.read_bytes()).hexdigest() == current_digest
    assert sha256(previous.read_bytes()).hexdigest() == previous_digest
    active = p.path / 'ledger' / 'active'
    witness = active.read_bytes()
    anchor = json.loads(witness)
    assert anchor['pending'] is None
    revision = anchor['head']['revision']
    assert type(revision) is int and revision > 0

    before = offline(p, p.exe)
    assert active.read_bytes() == witness
    assert before['build'] == current_version
    assert type(before['head']) is int and before['head'] == revision
    assert type(before['tasks']) is int and before['tasks'] == 0
    assert type(before['backlog']) is int and before['backlog'] >= 0
    assert type(before['paused']) is bool

    try:
        # The previous executable only receives status for the stopped candidate ledger.
        older = offline(p, previous)
    except CalledProcessError as exc:
        if exc.stderr and b'InvalidData' in exc.stderr and b'Busy' not in exc.stderr:
            print('S7.18a 跨版只读失败 · 5.47.0 离线状态拒读（InvalidData）', file=sys.stderr, flush=True)
        raise
    finally:
        assert active.read_bytes() == witness

    assert older['build'] == '5.47.0'
    for field in ('head', 'paused', 'tasks', 'backlog'):
        assert type(older[field]) is type(before[field]) and older[field] == before[field]
    assert offline(p, p.exe) == before and active.read_bytes() == witness
    assert sha256(previous.read_bytes()).hexdigest() == previous_digest
    assert sha256(p.exe.read_bytes()).hexdigest() == current_digest


def run(exe, version, scenario, *, expected_digest=None, previous=None):
    digest = sha256(exe.read_bytes()).hexdigest()
    if expected_digest is not None:
        assert digest == expected_digest
    with trial(exe) as p:
        state = p.status()
        assert state['mode'] == 'pilot' and state['pid'] == p.p.pid
        assert state['version'] == version and state['build'] == digest[:12]
        scenario(p)
        p.action('stop')
        assert p.p.wait(15) == 0
        if previous is not None:
            offline_previous_reader(p, digest, *previous, current_version=version)
    assert sha256(exe.read_bytes()).hexdigest() == digest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--expected-version', default='5.48.0', metavar='X.Y.Z')
    args = parser.parse_args()
    if not __debug__ or not args.exe.is_absolute() or (args.baseline and not args.baseline.is_absolute()):
        parser.error('须启用断言并指定受信程序绝对路径')
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version):
        parser.error('--expected-version must be X.Y.Z')
    try:
        exe = args.exe.resolve(strict=True)
        baseline = args.baseline.resolve(strict=True) if args.baseline else None
        expected_digest, previous = None, None
        if baseline:
            expected_digest = sha256(exe.read_bytes()).hexdigest()
            baseline_digest = sha256(baseline.read_bytes()).hexdigest()
            assert baseline != exe and baseline_digest != expected_digest
            run(baseline, '5.47.0', baseline_case, expected_digest=baseline_digest)
            previous = (baseline, baseline_digest)
        run(exe, args.expected_version, worker_case, expected_digest=expected_digest, previous=previous)
        print('S7.18a 处置岗通过 · 断线原号查效，同号分岗隔离，退回后接续', flush=True)
        run(exe, args.expected_version, reviewer_case, expected_digest=expected_digest)
        print('S7.18a 复验岗通过 · 断线原号查效，冷重开及换证隔离', flush=True)
        if previous is not None:
            assert sha256(previous[0].read_bytes()).hexdigest() == previous[1]
            print('S7.18a 旧版对照通过 · 5.47.0 本岗只支持按号查回执', flush=True)
            print(f'S7.18a 跨版只读通过 · 5.47.0 回读已停机的 {args.expected_version} 账本，原件与水位不变', flush=True)
        else:
            print('S7.18a 旧版对照跳过 · 未提供受信 5.47.0 宿主', flush=True)
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.18a 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
