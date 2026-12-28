"""Verify the replay dispute gate and acceptance advice on an isolated synthetic Pilot."""
import argparse
from copy import deepcopy
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import report_sha256
import repair_replay_receipt as receipts
from s7_native import calls, native, scoped_budget, trial, wait_for
from s712_escalation import accept
from s713_backend import binary, isolated as local_path
from s719_handoff import reports
from s719_plan import frozen
from s720_packet import bad_digest, expected, link, register_reports
from smoke import request
from test_revision_inspection import snapshot


def synthetic_pilot(host, fixture, digest, scenario):
    # The executor requires the s7 trial's specific pilot home and marker.
    # Capture init output as in the isolated fixture while preserving that layout.
    run = subprocess.run

    def quiet_init(command, *args, **kwargs):
        if command[:2] == [host, 'init']:
            kwargs['capture_output'] = True
            kwargs['timeout'] = 20
        return run(command, *args, **kwargs)

    with patch.object(subprocess, 'run', side_effect=quiet_init):
        trial(host, fixture, digest, scenario)


def exercise(p, source, repo, good, failed, revised, engine, digest, directory, *, divergent, version, no_report=False):
    assert p.status()['version'] == version
    check_advice = tuple(map(int, version.split('.'))) >= (5, 51, 1)
    alternate = deepcopy(revised)
    if divergent:
        probe = next(row for row in alternate['report']['attempts'] if row['outcome'] == 'passed')
        probe['proof'] = bad_digest(probe['proof'])
    observed = report_sha256(revised['report'])
    _, fields = register_reports(p, good, failed, alternate)
    assert fields['issue'] == 6
    assert (fields['next_sha256'] != observed) is divergent
    link(p, failed, alternate)
    packet = expected(fields, failed, alternate)
    git = snapshot(repo, source)

    def replay_cards(state, digest_value, label):
        cards = {row['id']: row for row in state['team']['integration']}
        projection = dict(**fields, observed_sha256=digest_value, state=label,
                          source='controller_reported_replay')
        for key in (fields['id'], fields['next']):
            assert cards[key]['replay'] == projection

    def report(observation, digest_value, label):
        original = p.call('team', request(p, 'integration', 'report_replay',
                                          **fields, observation=observation))
        assert original['ok'] is True
        replay_cards(p.status(), digest_value, label)

    if not no_report:
        report(dict(kind='unresolved'), None, 'unresolved')
    frozen_initial = frozen(p)
    reads = []

    def query(message):
        assert message == dict(area='integration_query', body=dict(op='verification_packet', **fields))
        result = p.call('team', message)['result']
        assert result == packet
        reads.append(True)
        return result

    options = dict(issue=6, query=query, engine=engine, engine_sha256=digest, directory=directory)
    label = 'different' if divergent else 'matched'
    history = dict(**fields, state=label, source='history', observed_sha256=observed)
    with patch.object(receipts, 'run_worker', wraps=receipts.run_worker) as worker:
        assert receipts.resume(repo, failed, alternate, **options) == dict(history, source='fresh')
        worker.assert_called_once()
    assert reads == [True, True] and frozen(p) == frozen_initial and snapshot(repo, source) == git
    saved = {path.name: path.read_bytes() for path in directory.iterdir()}

    state = p.status()
    items = state['items']
    assert [job['id'] for job in items] == list(range(1, 7)) and items[-1]['state'] == 'queued'
    assert not calls(p)
    if state['scheduler']['item'] != 6:
        p.call('team', request(p, 'planning', 'order', version=0, groups=[6, 1, 2, 3, 4, 5],
                               reason='isolated original fault only'))
    ready = p.status()
    assert ready['scheduler']['item'] == 6 and ready['scheduler']['state'] == 'approval'
    assert not calls(p) and native(ready)['used'] == 0
    (p.work / 'release-first').touch()
    scoped_budget(p, 3, groups=[6])
    reviewed = wait_for(p, lambda current: current['items'][-1]['state'] == 'acceptance',
                        'synthetic issue acceptance')
    assert reviewed['items'][:-1] == items[:-1]
    rows = calls(p)
    assert [phase for _, phase, _ in rows] == ['work', 'check', 'review']
    card = reviewed['items'][-1]
    assert card['id'] == 6 and card['run'] == rows[-1][0] and card['attempt'] == 1
    identity = dict(id=6, run=card['run'], attempt=card['attempt'])

    def unchanged_state():
        state = p.status()
        assert state['items'][:-1] == items[:-1] and calls(p) == rows
        assert not state['busy'] and state['executor_seat']['state'] == 'free'
        gate = native(state)
        assert gate['used'] == 3 and gate['remaining'] == 0 and gate['pending'] is None
        audit = state['team']['command_center']['audit']
        assert audit['ok']
        signed = [entry for entry in audit['operations'] if entry['event'] == 'accepted']
        return state['items'], state['team']['integration'], gate, signed

    def other_advice():
        view = p.status()['team']['command_center']['next']
        return {key: advice for key, advice in view.items() if key != '6'}

    def advice(expected_replay=None, *, ask=False):
        if not check_advice:
            return
        baseline = unchanged_state()
        state = p.status()
        scheduler = state['scheduler']
        center = state['team']['command_center']
        hint = center['next']['6']
        assert scheduler['item'] == 6 and scheduler['state'] == 'acceptance'
        if expected_replay is None:
            assert hint['kind'] == 'acceptance' and 'replay_state' not in hint
            return
        assert hint['kind'] == 'blocked' and hint['replay_state'] == expected_replay
        replay_cards(state, None if expected_replay == 'unresolved' else observed, expected_replay)
        assert hint['reason'] == scheduler['label'] and hint['action'] == scheduler['action']
        wording = {
            'unresolved': ('重测回报未决，暂不可签收', '只查原请求回执，禁止重发'),
            'different': ('重测摘要不一致，暂不可签收', '保留两份原件，沿原工单退回核对'),
        }
        assert (hint['reason'], hint['action']) == wording[expected_replay]
        if ask:
            reply = p.call('team', request(p, 'command_center', 'ask', job=6,
                                           text='原故障为什么还不能签收？'))['result']
            assert reply['linked'] is None
            after = p.status()
            turns = after['team']['command_center']['turns']
            assert len(turns) == len(center['turns']) + 1
            assert turns[-1]['job'] == 6 and turns[-1]['answer'].endswith(hint['text'])
            assert after['team']['command_center']['next'] == center['next']
            assert after['executor_seat'] == state['executor_seat']
            assert unchanged_state() == baseline

    def blocked(expected_replay):
        before = unchanged_state()
        assert before[0][-1] == card and not before[3]
        denied = p.call('command', dict(op='accept', request=str(uuid4()), **identity), want=409)
        assert denied['ok'] is False
        assert denied['error'] == '原故障的复验回报尚未匹配修订报告，不能签收'
        assert unchanged_state() == before
        advice(expected_replay, ask=True)

    if no_report:
        advice()
        initial_cards = unchanged_state()[1]
        assert all(row.get('replay') is None for row in initial_cards)
        accepted = accept(p, card)
        assert accepted['id'] == 6 and accepted['state'] == 'done'
        final = unchanged_state()
        assert [entry['job'] for entry in final[3]] == [6] and final[1] == initial_cards
        denied = p.call('team', request(p, 'integration', 'report_replay', **fields,
                                        observation=dict(kind='unresolved')), want=409)
        assert denied['ok'] is False and unchanged_state() == final
        assert snapshot(repo, source) == git
        assert {path.name: path.read_bytes() for path in directory.iterdir()} == saved
        p.action('stop')
        assert p.p.wait(15) == 0
        return

    blocked('unresolved')
    reads.clear()
    before_lookup = unchanged_state()
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('receipt must not rerun')) as worker:
        assert receipts.recover(repo, failed, alternate, **options) == history
        worker.assert_not_called()
    assert reads == [True, True] and unchanged_state() == before_lookup
    other_before = other_advice() if check_advice else None
    report(dict(kind='observed', observed_sha256=observed), observed, label)
    if check_advice:
        assert other_advice() == other_before
    assert unchanged_state()[0][-1] == card and not unchanged_state()[3]
    if divergent:
        blocked('different')
    else:
        advice()

    first = p.p
    p.action('stop')
    assert first.wait(15) == 0
    p.start()
    assert p.p is not first and p.p.poll() is None and p.status()['version'] == version
    replay_cards(p.status(), observed, label)
    assert unchanged_state()[0][-1] == card and not unchanged_state()[3]
    if divergent:
        blocked('different')
        reason = 'isolated replay discrepancy'
        p.action('return', **identity, reason=reason)
        jobs, _, _, signed = unchanged_state()
        returned = jobs[-1]
        assert returned['state'] == 'queued' and not signed
        assert all(returned[key] == value for key, value in identity.items())
        preserved = ('attempt', 'candidate', 'author', 'reviewer', 'review')
        assert len(returned['prior']) == len(card['prior']) + 1
        assert returned['prior'][-1] == dict(
            {key: card[key] for key in preserved}, reason=reason,
        )
    else:
        advice()
        accepted = accept(p, card)
        assert accepted['id'] == 6 and accepted['state'] == 'done'
        assert [entry['job'] for entry in unchanged_state()[3]] == [6]
    assert snapshot(repo, source) == git
    assert {path.name: path.read_bytes() for path in directory.iterdir()} == saved
    p.action('stop')
    assert p.p.wait(15) == 0

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--expected-version', default='5.51.1', metavar='X.Y.Z')
    args = parser.parse_args()
    if (not __debug__ or not args.host.is_absolute() or not args.fixture.is_absolute()
            or not re.fullmatch(r'(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}', args.expected_version)):
        parser.error('assertions, absolute trusted program paths and X.Y.Z version required')
    try:
        host, fixture = local_path(args.host), local_path(args.fixture)
        engine = local_path(host.with_name('workflow-batch' + host.suffix))
        paths = host, engine, fixture
        digests = [binary(path, synthetic=path == fixture) for path in paths]
        assert len(set(digests)) == 3
        with TemporaryDirectory(prefix='w722-') as temporary:
            root = Path(temporary).resolve()
            git_root = root / 'git'

            git_root.mkdir()

            material = reports(git_root, engine)
            for label in ('different', 'matched', 'no-report'):
                directory = root / label / 'receipt'
                directory.mkdir(parents=True)
                def scenario(p):
                    exercise(p, *material, engine, digests[1], directory,
                             divergent=label == 'different', version=args.expected_version,
                             no_report=label == 'no-report')

                synthetic_pilot(host, fixture, digests[0], scenario)
        assert [binary(path, synthetic=path == fixture) for path in paths] == digests
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.22b failed at line {line}', file=sys.stderr)
        return 1
    print(f'PASS S7.22b {args.expected_version}: unresolved and different block acceptance, matched permits explicit acceptance')
    return 0


if __name__ == '__main__':
    sys.exit(main())
