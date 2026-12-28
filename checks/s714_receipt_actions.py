"""Exercise S7.14 command receipts against disposable Pilots and the S7 synthetic executor.

python -I -B -X utf8 checks/s714_receipt_actions.py ABS_HOST ABS_S7_FIXTURE
"""
import argparse
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s713_backend import InvalidInput, binary, child_environment, digest_matches, isolated
from s714_settle import command_receipt, operations
from s714_snapshot import active
from s79_trust import poll
from s7_native import calls, native, quiet, scoped_budget, trial, wait_for


def envelope(op, job, **fields):
    return dict(op=op, request=str(uuid4()), id=job['id'], attempt=job['attempt'],
                run=job['run'], **fields)


def stable(p, count):
    state = quiet(p, count)
    gate = native(state)
    assert state['paused'] and gate['remaining'] == 0
    return (
        active(p)['head'], state['revision'], state['items'], operations(state),
        state['executor_seat'], gate['used'], gate['pending'], calls(p),
        sorted(entry.name for entry in (p.path / 'runs').iterdir()),
    )


def reject_conflict(p, route, cmd):
    reply = p.call(route, cmd, want=409)
    assert reply == {'ok': False, 'error': '请求编号已用于不同操作'}


def replay_checks(p, cmd, count):
    before = stable(p, count)
    command_receipt(p, cmd, recorded=True)
    command_receipt(p, dict(reversed(tuple(cmd.items()))), recorded=True)
    unknown = dict(cmd, request=str(uuid4()))
    command_receipt(p, unknown, recorded=False)
    p.call('command', unknown, want=409)
    command_receipt(p, unknown, recorded=False)
    altered = dict(cmd, run=cmd['run'] + 1)
    reject_conflict(p, 'command/receipt', altered)
    reject_conflict(p, 'command', altered)
    assert p.call('command', cmd) == {'ok': True, 'action': 'ok'}
    command_receipt(p, cmd, recorded=True)
    assert stable(p, count) == before, 'receipt lookup or replay changed durable state'
    return before


def restart(p):
    epoch = p.status()['team']['gateway']['epoch']
    original = p.p
    p.action('stop')
    assert original.wait(20) == 0
    p.start()
    state = p.status()
    assert state['mode'] == 'pilot' and state['pid'] == p.p.pid
    assert state['team']['gateway']['epoch'] != epoch and state['paused']


def verify_durability(p, cmd, count):
    before = replay_checks(p, cmd, count)
    restart(p)
    after = replay_checks(p, cmd, count)
    # Stop and startup can advance the journal. Business facts must survive intact.
    assert after[2:] == before[2:]


def enqueue(p):
    p.action('new', title='S7.14 command receipt fixture', detail='S7-A2')


def reviewed(p, attempt=1):
    scoped_budget(p, 3, groups=[1])
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'fixture review')
    job, = state['items']
    assert job['attempt'] == attempt and job['review'] == 'PASS\nverified-S7-A2'
    assert [phase for _, phase, _ in calls(p)] == ['work', 'check', 'review'] * attempt
    p.action('pause')
    return job


def run_original(p, cmd):
    command_receipt(p, cmd, recorded=False)
    assert p.call('command', cmd) == {'ok': True, 'action': 'ok'}
    job, = p.status()['items']
    assert all(job[key] == cmd[key] for key in ('id', 'run', 'attempt'))
    return job


def accept_receipt(p):
    enqueue(p)
    cmd = envelope('accept', reviewed(p))
    assert run_original(p, cmd)['state'] == 'done'
    accepted, = [row for row in operations(p.status()) if row['event'] == 'accepted']
    assert accepted['job'] == cmd['id'] and accepted['facts']['request'] == cmd['request']
    verify_durability(p, cmd, 3)


def manual_return(p, reviewed_job):
    cmd = envelope('return', reviewed_job, reason='Synthetic request for a correction')
    after = run_original(p, cmd)
    prior = after['prior'][-1]
    assert prior['reason'] == cmd['reason'] and prior['review'] == reviewed_job['review']
    assert after['phase'] == 'work' and after['checks'] == len(after['prior'])
    return cmd, after


def return_receipt(p):
    enqueue(p)
    cmd, after = manual_return(p, reviewed(p))
    assert after['state'] == 'queued' and len(after['prior']) == 1
    verify_durability(p, cmd, 3)


def retry_receipt(p):
    (p.work / 'check-mode').write_text('dirty', encoding='ascii')
    enqueue(p)
    scoped_budget(p, 2, groups=[1])
    blocked, = poll(p, 'blocked')['items']
    assert blocked['phase'] == 'check'
    assert [phase for _, phase, _ in calls(p)] == ['work', 'check']
    p.action('pause')
    cmd = envelope('retry', blocked, reason='Synthetic preflight reviewed for retry')
    after = run_original(p, cmd)
    assert after['state'] == 'queued' and after['phase'] == 'check' and not after['error']
    verify_durability(p, cmd, 2)


def split_negative_only(p):
    # Fresh Pilot returns preserve PASS reviews. The split action accepts five
    # legacy misclassified RETURN records, which this fixture cannot create.
    enqueue(p)
    manual_return(p, reviewed(p))
    p.action('resume')
    returned_cmd, job = manual_return(p, reviewed(p, attempt=2))
    assert job['state'] == 'returned' and not job['split'] and len(job['prior']) == 2
    cmd = envelope('split', job, reason='Attempt to split ordinary Pilot return records')

    def check_split(send):
        before = stable(p, 6)
        command_receipt(p, cmd, recorded=False)
        reject_conflict(p, 'command/receipt', dict(cmd, request=returned_cmd['request']))
        if send:
            assert p.call('command', cmd, want=409)['ok'] is False
        command_receipt(p, cmd, recorded=False)
        command_receipt(p, returned_cmd, recorded=True)
        assert stable(p, 6) == before, 'split lookup or rejection changed durable state'
        return before

    before = check_split(send=True)
    restart(p)
    assert check_split(send=False)[2:] == before[2:]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', type=Path)
    parser.add_argument('fixture', type=Path)
    args = parser.parse_args()
    if not __debug__ or not args.host.is_absolute() or not args.fixture.is_absolute():
        parser.error('Use absolute binary paths and enable assertions')
    try:
        programs = {'host': isolated(args.host), 'fixture': isolated(args.fixture)}
        if programs['host'].samefile(programs['fixture']):
            parser.error('Use separate host and fixture executables')
        pinned = {name: binary(path, synthetic=name == 'fixture') for name, path in programs.items()}
    except (InvalidInput, OSError):
        parser.error('Provide trusted executable files and the marked S7 synthetic executor')

    failures = []
    cases = [('accept', accept_receipt), ('return', return_receipt), ('retry', retry_receipt),
             ('split', split_negative_only)]
    with tempfile.TemporaryDirectory(prefix='workflow-s714-command-') as temp:
        with patch.dict(os.environ, child_environment(temp), clear=True):
            for name, scenario in cases:
                if not digest_matches(programs, pinned, programs):
                    raise SystemExit('Validated executable changed before the isolated scenario')
                try:
                    trial(programs['host'], programs['fixture'], pinned['host'], scenario)
                except Exception as failure:
                    failures.append(name)
                    print(f'FAIL {name} ({type(failure).__name__})', file=sys.stderr, flush=True)
                else:
                    result = 'rejection and absent receipt only' if name == 'split' else 'durable successful receipt'
                    print(f'PASS {name}: {result}', flush=True)
                if not digest_matches(programs, pinned, programs):
                    raise SystemExit('Validated executable changed during the isolated scenario')
    if failures:
        raise SystemExit('S7.14 command receipt failures: ' + ', '.join(failures))


if __name__ == '__main__':
    main()
