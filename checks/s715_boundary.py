"""S7.15c isolated selfhost boundary and separate positive Pilot control.

python -I -B -X utf8 checks/s715_boundary.py ABS_HOST ABS_S7_FIXTURE
"""
import argparse
from contextlib import contextmanager
from hashlib import sha256
import json
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot
from s4b_web import request as team_request
from s715_roles import waterline
from s79_roles import fault, incident, repair, role

MARKER = b'WORKFLOW_S7_SYNTHETIC_EXECUTOR_ONLY_V1'
OBSERVER, WORKER, REVIEWER = 30, 3, 4
INACTIVE = 31


@contextmanager
def isolated(exe, fixture, mode, digest):
    with tempfile.TemporaryDirectory(prefix='workflow-s715-boundary-') as tmp:
        work = Path(tmp).resolve(strict=True)
        source = work / 'source'
        home = work / 'instance'
        source.mkdir()
        # Reserve no pre-existing home, listener or project. Initialize the intended
        # mode once with an executor that cannot perform actual provider work.
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        subprocess.run(
            [exe, 'init', home, mode, source, 'f' * 40, str(port), fixture],
            cwd=work, check=True, timeout=20, capture_output=True,
        )
        config = json.loads((home / 'config.json').read_bytes())
        assert config['mode'] == mode and Path(config['codex']).resolve() == fixture
        assert Path(config['root']).resolve() == source and config['port'] == port
        p = Pilot.__new__(Pilot)
        p.exe, p.work, p.path = exe, work, home
        p.port, p.access, p.seats, p.token = port, config['access'], {}, ''
        try:
            p.start()
            state = p.status()
            assert state['mode'] == mode and state['pid'] == p.p.pid and state['build'] == digest[:12]
            assert Path(state['root']).resolve() == source
            yield p, mode
        finally:
            if hasattr(p, 'p'):
                p.kill()


def no_dispatch(p, mode):
    state = p.status()
    gate = state['team']['gateway']['codex']
    audit = state['team']['command_center']['audit']
    center = state['team']['resource_center']
    assert state['mode'] == mode and not state['issue'] and not state['busy']
    assert not state['items'] and state['executor_seat']['state'] == 'free'
    assert not gate['enabled'] and not gate['remaining'] and gate['pending'] is None
    assert gate['used'] == gate['codex_used'] == gate['deepseek_used'] == 0
    assert audit['ok'] and not audit['operations'] and not center['grants'] and not center['leases']
    assert not any((p.path / 'runs').iterdir())


def action(p, op, **body):
    return dict(area='resource_center', request=str(uuid4()), expected=p.status()['team']['version'],
                body=dict(op=op, id=1, evidence='isolated role boundary', **body))


def verification(p, ticket):
    return team_request(p, 'resource_center', 'verify_repair', id=1, ticket=ticket,
                        passed=True, evidence='synthetic independent check')


def exact_receipt(p, original, actor, expected=None):
    before = waterline(p)
    reply = p.call('team', dict(area='receipt_query', body=original), actor=actor,
                   want=409 if expected is None else 200)
    if expected is None:
        assert reply['ok'] is False and 'result' not in reply
    else:
        found, accepted = expected
        assert reply == dict(ok=True, result=dict(request=original['request'], found=found, accepted=accepted))
        assert reply['ok'] is True and reply['result']['found'] is found
        assert reply['result']['accepted'] is accepted
    assert waterline(p) == before


def own_number_receipt(p, original, actor):
    before = waterline(p)
    request = original['request']
    reply = p.call('team', dict(area='receipt', request=request), actor=actor)['result']
    assert reply == dict(actor=actor, request=request, found=True, accepted=True)
    assert waterline(p) == before


def prepare(p, mode):
    no_dispatch(p, mode)
    fault(p)
    assert incident(p)['state'] == 'open'
    for actor in (OBSERVER, WORKER, REVIEWER):
        role(p, actor)
    p.issue(WORKER)
    p.issue(REVIEWER)
    p.seats[OBSERVER] = p.call('seat', dict(op='observe', actor=OBSERVER))['seat']
    no_dispatch(p, mode)


def summary(p):
    result = p.call('team', dict(area='summary', body=dict(protocol=1, surface='s715-boundary', capability='observe')),
                    actor=OBSERVER)['result']
    assert result['protocol'] == 1 and result['actor'] == OBSERVER
    return result


def health(p, want):
    return p.call('team', dict(area='health_query', body=dict(id=1)), actor=OBSERVER, want=want)


def selfhost(p, mode):
    prepare(p, mode)
    old_key = p.seats[OBSERVER]
    pre = waterline(p)
    snapshot = incident(p)
    old_summary = summary(p)
    denied = p.call('seat', dict(op='observe_health', actor=OBSERVER, guard=1), want=400)
    assert denied['ok'] is False and 'seat' not in denied and 'Pilot' in denied['error']
    denied = health(p, 409)
    assert denied['ok'] is False and 'result' not in denied
    assert p.seats[OBSERVER] == old_key and summary(p) == old_summary
    # The real selfhost incident and writable actors exist. No valid grant can be
    # minted here, so withdrawal/submission are tested at the mode gate.
    for actor, envelope in [
        (1, action(p, 'delegate_repair', worker=WORKER, verifier=REVIEWER)),
        (1, action(p, 'withdraw_repair', grant=1)),
        (WORKER, action(p, 'submit_repair', grant=1)),
    ]:
        denied = p.call('team', envelope, actor=actor, want=409)
        assert denied['ok'] is False and 'Pilot' in denied['error']
        request = envelope['request']
        if actor == 1:
            lookup = p.call('team', dict(area='receipt_query', body=envelope))['result']
            assert lookup == dict(request=request, found=False, accepted=None)
        else:
            lookup = p.call('team', dict(area='receipt', request=request), actor=actor)['result']
            assert lookup == dict(actor=actor, request=request, found=False, accepted=None)
            exact_receipt(p, envelope, actor)
        assert waterline(p) == pre
    assert incident(p) == snapshot and waterline(p) == pre
    assert summary(p) == old_summary
    ticket = repair(p, actor=REVIEWER)['ticket']
    original = verification(p, ticket)
    assert p.call('team', original, actor=REVIEWER)['result']['passed']
    assert incident(p)['state'] == 'verified'
    own_number_receipt(p, original, REVIEWER)
    for actor in (REVIEWER, WORKER, OBSERVER):
        exact_receipt(p, original, actor)
    no_dispatch(p, mode)


def pilot(p, mode):
    prepare(p, mode)
    version = tuple(int(part) for part in p.status()['version'].split('.'))
    assert len(version) == 3
    supports_exact_repair = version >= (5, 48, 0)
    p.seats[OBSERVER] = p.call('seat', dict(op='observe_health', actor=OBSERVER, guard=1))['seat']
    result = health(p, 200)['result']
    assert result['id'] == 1 and result['state'] == 'open'
    first = p.call('team', action(p, 'delegate_repair', worker=WORKER, verifier=REVIEWER))['result']
    withdrawn = p.call('team', action(p, 'withdraw_repair', grant=first['grant']))['result']
    assert withdrawn['withdrawn'] and withdrawn['grant'] == first['grant']
    second = p.call('team', action(p, 'delegate_repair', worker=WORKER, verifier=REVIEWER))['result']
    assert second['grant'] != first['grant']
    submission = action(p, 'submit_repair', grant=second['grant'])
    if supports_exact_repair:
        exact_receipt(p, submission, WORKER, (False, None))
    ticket = p.call('team', submission, actor=WORKER)['result']['ticket']
    original = verification(p, ticket)
    if supports_exact_repair:
        exact_receipt(p, original, REVIEWER, (False, None))
    assert p.call('team', original, actor=REVIEWER)['result']['passed']
    assert incident(p)['state'] == 'verified'

    if supports_exact_repair:
        pilot_repair_receipts(p, submission, original)
    else:
        exact_receipt(p, submission, WORKER)
        exact_receipt(p, original, REVIEWER)
    no_dispatch(p, mode)


def pilot_repair_receipts(p, submission, original):
    role(p, INACTIVE, active=False)
    p.issue(INACTIVE)
    for command, owner, other in ((submission, WORKER, REVIEWER), (original, REVIEWER, WORKER)):
        exact_receipt(p, command, owner, (True, True))
        exact_receipt(p, command, other, (False, None))
        altered = dict(command, body=dict(command['body'], evidence='different original evidence'))
        exact_receipt(p, altered, owner)
        for denied in (OBSERVER, INACTIVE):
            exact_receipt(p, command, denied)

    notice = p.team(1, 'inbox_send', mode='each', roles=[WORKER], groups=['checks'],
                    summary='isolated non-repair receipt', until=int(time.time()) + 300)
    unrelated = team_request(p, 'inbox', 'inbox_take', id=notice['id'])
    assert p.call('team', unrelated, actor=WORKER)['ok'] is True
    own_number_receipt(p, unrelated, WORKER)
    exact_receipt(p, unrelated, WORKER)

    rejected = verification(p, original['body']['ticket'] + 1)
    assert p.call('team', rejected, actor=REVIEWER, want=409)['ok'] is False
    exact_receipt(p, rejected, REVIEWER, (True, False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    args = parser.parse_args()
    if not __debug__ or not args.exe.is_absolute() or not args.fixture.is_absolute():
        parser.error('须启用断言并指定宿主及固定试验执行器的绝对路径')
    try:
        exe, fixture = args.exe.resolve(strict=True), args.fixture.resolve(strict=True)
        assert exe.is_file() and fixture.is_file() and exe != fixture and MARKER in fixture.read_bytes()
        digest = sha256(exe.read_bytes()).hexdigest()
        for mode, scenario in [('selfhost', selfhost), ('pilot', pilot)]:
            with isolated(exe, fixture, mode, digest) as (p, actual_mode):
                scenario(p, actual_mode)
                p.action('stop')
                assert p.p.wait(15) == 0
            print(f'S7.15c {mode} 通过 · 独立临时账本，无派发或执行', flush=True)
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.15c 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
