"""S7.22d one-send replay reporting from a real local receipt on a private Pilot.

python -I -B -X utf8 checks/s722_relay.py ABS_HOST ABS_FIXTURE [--expected-version 5.51.0]
"""
import argparse
from copy import deepcopy
from http.client import RemoteDisconnected
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch
from uuid import UUID

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import read_json, report_sha256, wire
import repair_replay_receipt as receipts
from repair_replay_relay import relay, run_reserved
from repair_replay_start import arm_replay
from repair_replay_follow import follow_replay
from s713_backend import binary, isolated as local_path, same_json_value
from s715_boundary import isolated
from s719_handoff import reports
from s719_plan import frozen
from s720_packet import bad_digest, expected, link, register_reports
from s722_replay import UNRESOLVED, cards, cold_audit, persist, projection, restart, stop
from smoke import request
from test_revision_inspection import snapshot


def directory_bytes(directory):
    return {path.name: path.read_bytes() for path in directory.iterdir()}


def reject_run(callback):
    try:
        callback()
    except ValueError:
        return
    raise AssertionError('guarded replay unexpectedly ran')


def exercise_start(p, repo, failed, revised, fields, prior, location, *, cold=None):
    parent = location.with_name(location.name + '-start')
    directory = parent / 'receipt'
    parent.mkdir()
    directory.mkdir()
    pilot_root = Path(p.status()['root']).resolve(strict=True)
    unresolved = projection(fields, UNRESOLVED)
    packet_frame = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    original = []
    lookups = []
    interrupt_lookup = cold is not None

    def query(frame):
        if frame == packet_frame:
            return p.call('team', frame)['result']
        assert len(original) == 1
        assert frame == dict(area='receipt_query', body=original[0])
        lookups.append(deepcopy(frame))
        if interrupt_lookup:
            raise RemoteDisconnected('fixture interrupts original receipt lookup')
        result = p.call('team', frame)['result']
        found = cold is not None
        assert same_json_value(result, dict(
            request=original[0]['request'], found=found, accepted=True if found else None))
        return result

    def send(frame):
        assert not original
        number = UUID(frame['request'])
        assert number.version == 4 and str(number) == frame['request']
        assert same_json_value(frame, dict(
            request=frame['request'], area='integration', expected=p.status()['team']['version'],
            body=dict(op='report_replay', **fields, observation=UNRESOLVED)))
        original.append(deepcopy(frame))
        if cold is not None:
            assert same_json_value(p.call('team', frame), dict(ok=True, result=unresolved))
        raise RemoteDisconnected('fixture loses transport response')

    def arm(transmit):
        return arm_replay(repo, failed, revised, issue=fields['issue'], query=query, status=p.status,
                          pilot_root=pilot_root, directory=directory, send=transmit)

    assert arm(send) == 'pending'
    assert len(original) == 1 and lookups == [dict(area='receipt_query', body=original[0])]
    if cold is not None:
        cards(p, fields, prior, unresolved)
        version, digest = cold
        restart(p, stop(p), version, digest)
        prior = cold_audit(p, prior)
        before = cards(p, fields, prior, unresolved)
    else:
        assert frozen(p) == prior
        before = prior

    interrupt_lookup = False
    lookups.clear()
    forbidden_send = Mock(side_effect=AssertionError('replay start must reuse the original request'))
    assert arm(forbidden_send) == ('confirmed' if cold is not None else 'pending')
    forbidden_send.assert_not_called()
    assert len(original) == 1 and lookups == [dict(area='receipt_query', body=original[0])]
    assert frozen(p) == before
    return prior, unresolved


def exercise(p, material, engine, engine_digest, host_digest, version, location, *, divergent, fixture):
    source, repo, good, failed, revised = material
    alternate = deepcopy(revised)
    if divergent:
        probe = next(row for row in alternate['report']['attempts'] if row['outcome'] == 'passed')
        probe['proof'] = bad_digest(probe['proof'])
    observed = report_sha256(revised['report'])
    _, fields = register_reports(p, good, failed, alternate)
    assert (fields['next_sha256'] != observed) is divergent
    link(p, failed, alternate)
    prior = frozen(p)
    initial_git = snapshot(repo, source)
    input_proofs = wire([failed, revised, alternate])

    directory = location / 'receipt'
    outbox = directory.with_name(directory.name + '.relay')
    pilot_root = Path(p.status()['root']).resolve(strict=True)
    directory.mkdir()
    outbox.mkdir()
    options = dict(issue=fields['issue'], engine=engine, engine_sha256=engine_digest, directory=directory)
    packet = expected(fields, failed, alternate)
    packet_frame = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    queries = []
    sent = []
    committed = []
    timeline = []

    def query(frame):
        assert frame == packet_frame or (len(sent) == 1 and frame == dict(area='receipt_query', body=sent[0]))
        result = p.call('team', frame)['result']
        if frame == packet_frame:
            assert same_json_value(result, packet)
        else:
            known = dict(request=sent[0]['request'], found=divergent, accepted=True if divergent else None)
            assert same_json_value(result, known)
            timeline.append('receipt')
        queries.append(deepcopy(frame))
        return result

    original_location = set(location.iterdir())
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('unreported replay must not run')) as worker:
        reject_run(lambda: run_reserved(repo, failed, alternate, query=query, pilot_root=pilot_root,
                                        status=p.status, **options))
        worker.assert_not_called()
    assert set(location.iterdir()) == original_location
    assert not directory_bytes(directory) and not directory_bytes(outbox)
    assert frozen(p) == prior and snapshot(repo, source) == initial_git
    queries.clear()

    prior, unresolved = exercise_start(
        p, repo, failed, alternate, fields, prior, location, cold=(version, host_digest))
    initial = cards(p, fields, prior, unresolved)
    label = 'different' if divergent else 'matched'
    history = dict(**fields, observed_sha256=observed, state=label, source='history')
    observation = dict(kind='observed', observed_sha256=observed)
    projected = projection(fields, observation)
    current_projection = projected if divergent else unresolved
    expected_state = 'confirmed' if divergent else 'pending'

    with patch.object(receipts, 'run_worker', wraps=receipts.run_worker) as worker:
        assert same_json_value(
            run_reserved(repo, failed, alternate, query=query, pilot_root=pilot_root,
                         status=p.status, **options), dict(history, source='fresh'))
        worker.assert_called_once()
    assert queries == [packet_frame, packet_frame] and frozen(p) == initial
    prior_receipt = directory_bytes(directory)
    assert not directory_bytes(outbox)
    if divergent:
        before_original = frozen(p)
        before_parent = set(location.iterdir())
        with isolated(p.exe, fixture, 'pilot', host_digest) as (other, _):
            assert other.status()['version'] == version
            other_root = Path(other.status()['root']).resolve(strict=True)
            assert other_root != pilot_root
            _, other_fields = register_reports(other, good, failed, alternate)
            assert same_json_value(other_fields, fields)
            link(other, failed, alternate)
            other_prior = frozen(other)
            _, other_unresolved = persist(other, other_fields, UNRESOLVED, other_prior)
            assert same_json_value(other_unresolved, unresolved)
            before_other = cards(other, fields, other_prior, unresolved)

            def other_query(frame):
                assert frame == packet_frame
                result = other.call('team', frame)['result']
                assert same_json_value(result, packet)
                return result

            forbidden_send = Mock(side_effect=AssertionError('another Pilot must not transmit'))
            reject_run(lambda: relay(repo, failed, alternate, query=other_query, status=other.status,
                                     send=forbidden_send, outbox=outbox, pilot_root=other_root, **options))
            forbidden_send.assert_not_called()
            assert frozen(other) == before_other and frozen(p) == before_original
            assert not directory_bytes(outbox) and set(location.iterdir()) == before_parent
            assert directory_bytes(directory) == prior_receipt
            stop(other)
        assert frozen(p) == before_original

    def read_status():
        live = p.status()
        assert Path(live['root']).resolve(strict=True) == pilot_root and live['version'] == version
        rows = {row['id']: row for row in live['team']['integration']}
        both = [rows[identity]['replay'] for identity in (fields['id'], fields['next'])]
        assert same_json_value(both[0], both[1])
        timeline.append(('status', both[0]['state']))
        return live

    def send(original):
        assert not sent
        number = UUID(original['request'])
        assert number.version == 4 and str(number) == original['request']
        wanted = dict(area='integration', request=original['request'], expected=p.status()['team']['version'],
                      body=dict(op='report_replay', **fields, observation=observation))
        assert same_json_value(original, wanted)
        assert read_json((outbox / 'reservation.json').read_bytes())['original'] == original
        sent.append(deepcopy(original))
        timeline.append('send')
        if divergent:
            result = p.call('team', original)
            assert same_json_value(result, dict(ok=True, result=projected))
            committed.append(original['request'])
        raise RemoteDisconnected('fixture loses response' if divergent else 'fixture loses transport before POST')

    def transfer(*, transmit=None, lookup=query):
        return relay(repo, failed, alternate, query=lookup, status=read_status,
                     send=transmit, outbox=outbox, pilot_root=pilot_root, **options)

    with patch.object(receipts, 'run_worker', side_effect=AssertionError('relay must never rerun')) as worker:
        queries.clear()
        assert same_json_value(receipts.recover(repo, failed, alternate, query=query, **options), history)
        assert queries == [packet_frame, packet_frame] and frozen(p) == initial
        assert not directory_bytes(outbox) and directory_bytes(directory) == prior_receipt

        queries.clear()
        assert transfer(transmit=send) == expected_state
        receipt_frame = dict(area='receipt_query', body=sent[0])
        assert [frame for frame in queries if frame != packet_frame] == [receipt_frame]
        receipt_at = timeline.index('receipt')
        assert timeline.index('send') < receipt_at and ('status', 'unresolved') in timeline[:receipt_at]
        if divergent:
            assert ('status', 'different') in timeline[receipt_at + 1:]
            assert p.status()['team']['version'] > sent[0]['expected']
        else:
            assert frozen(p) == initial
        expected_commits = [sent[0]['request']] if divergent else []
        assert committed == expected_commits
        saved = directory_bytes(outbox)
        assert set(saved) == {'replay.lock', 'reservation.json'}
        before_cold = cards(p, fields, prior, current_projection)

        process = stop(p)
        restart(p, process, version, host_digest)
        prior = cold_audit(p, prior)
        cold = cards(p, fields, prior, current_projection)
        assert cold[1:3] == before_cold[1:3] and cold[4] == before_cold[4]
        forbidden_send = Mock(side_effect=AssertionError('existing outbox must not transmit'))
        for transmit in (None, forbidden_send):
            queries.clear()
            assert transfer(transmit=transmit) == expected_state
            assert [frame for frame in queries if frame != packet_frame] == [receipt_frame]
            assert frozen(p) == cold and directory_bytes(outbox) == saved
        forbidden_send.assert_not_called()

        if not divergent:
            forged = []

            def false_positive(frame):
                result = query(frame)
                if frame == receipt_frame:
                    forged.append(frame)
                    return dict(result, found=True, accepted=True)
                return result

            try:
                assert transfer(transmit=forbidden_send, lookup=false_positive) == 'pending'
            except ValueError:
                pass
            assert forged == [receipt_frame]
            forbidden_send.assert_not_called()
        worker.assert_not_called()

    assert sent == [receipt_frame['body']] and committed == expected_commits
    assert frozen(p) == cold and directory_bytes(directory) == prior_receipt and directory_bytes(outbox) == saved
    assert snapshot(repo, source) == initial_git and wire([failed, revised, alternate]) == input_proofs


def unsent_start(p, material, location):
    source, repo, good, failed, revised = material
    _, fields = register_reports(p, good, failed, revised)
    link(p, failed, revised)
    prior = frozen(p)
    before_git = snapshot(repo, source)
    exercise_start(p, repo, failed, revised, fields, prior, location)
    assert frozen(p) == prior
    assert snapshot(repo, source) == before_git


def drift_after_reservation(p, material, engine, engine_digest, location):
    source, repo, good, failed, revised = material
    _, fields = register_reports(p, good, failed, revised)
    link(p, failed, revised)
    prior = frozen(p)
    _, unresolved = persist(p, fields, UNRESOLVED, prior)
    before = cards(p, fields, prior, unresolved)
    before_git = snapshot(repo, source)
    directory = location / 'receipt'
    directory.mkdir()
    pilot_root = Path(p.status()['root']).resolve(strict=True)
    intent = receipts.intent_path(directory, fields)
    packet = expected(fields, failed, revised)
    frame = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    query_calls = []
    observed_versions = []

    def query(incoming):
        assert incoming == frame
        query_calls.append(deepcopy(incoming))
        result = p.call('team', incoming)['result']
        assert same_json_value(result, packet)
        return result

    def drift_status():
        live = p.status()
        if (directory / receipts.RESERVATION).is_file() and not observed_versions:
            assert intent.is_file() and not (directory / receipts.OUTCOME).exists()
            result = p.call('team', request(p, 'command_center', 'ask', job=fields['issue'],
                                           text='原故障为什么还不能签收？'))['result']
            assert result['linked'] is None
            changed = p.status()
            observed_versions.extend([live['team']['version'], changed['team']['version']])
            assert observed_versions[1] > observed_versions[0]
            return changed
        return live

    options = dict(issue=fields['issue'], query=query, engine=engine,
                   engine_sha256=engine_digest, directory=directory)
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('version drift must not run')) as worker:
        reject_run(lambda: run_reserved(repo, failed, revised, pilot_root=pilot_root,
                                        status=drift_status, **options))
        assert len(observed_versions) == 2 and query_calls
        assert set(directory_bytes(directory)) == receipts.RESERVED and intent.is_file()
        reserved = directory_bytes(directory)
        reserved_intent = intent.read_bytes()
        assert receipts.recover(repo, failed, revised, **options) == dict(
            **fields, state='unresolved', source='history')
        reject_run(lambda: run_reserved(repo, failed, revised, pilot_root=pilot_root,
                                        status=p.status, **options))
        worker.assert_not_called()

    after = frozen(p)
    assert after[1:3] == before[1:3] and after[4] == before[4]
    assert after[3]['operations'] == before[3]['operations']
    assert directory_bytes(directory) == reserved and intent.read_bytes() == reserved_intent
    assert snapshot(repo, source) == before_git


def follow_case(p, material, engine, engine_digest, host_digest, version, location, *,
                fence_fault=None, deferred_result=False):
    source, repo, good, failed, revised = material
    alternate = deepcopy(revised)
    passed = next(row for row in alternate['report']['attempts'] if row['outcome'] == 'passed')
    passed['proof'] = bad_digest(passed['proof'])
    _, fields = register_reports(p, good, failed, alternate)
    link(p, failed, alternate)
    prior = frozen(p)
    original_git = snapshot(repo, source)
    proofs = wire([failed, revised, alternate])
    pilot_root = Path(p.status()['root']).resolve(strict=True)

    start = location.with_name(location.name + '-start') / 'receipt'
    start.mkdir(parents=True)
    directory = location / 'receipt'
    outbox = directory.with_name(directory.name + '.relay')
    directory.mkdir(parents=True)
    outbox.mkdir()
    packet_frame = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    packet = expected(fields, failed, alternate)
    unresolved = projection(fields, UNRESOLVED)
    observation = dict(kind='observed', observed_sha256=report_sha256(revised['report']))
    terminal = projection(fields, observation)
    assert terminal['state'] == 'different'
    sent = {}
    lookups = []
    start_offline = True
    corrupt_start = False
    start_reservation = start / receipts.RESERVATION
    follow_intent = start.parent / 'replay-follow.intent'
    fault_seen = []

    def break_start(point):
        assert not fault_seen
        start_reservation.write_bytes(b'{')
        fault_seen.append(point)

    def read_status():
        current = p.status()
        if (fence_fault == 'status' and not fault_seen and follow_intent.is_file()
                and (directory / receipts.RESERVATION).is_file()):
            break_start('status')
        return current

    def query(frame):
        if frame == packet_frame:
            value = p.call('team', frame)['result']
            assert same_json_value(value, packet)
            if fence_fault == 'packet' and not fault_seen and follow_intent.is_file():
                assert not (directory / receipts.RESERVATION).exists()
                break_start('packet')
            return value
        assert frame['area'] == 'receipt_query'
        original = frame['body']
        kind = original['body']['observation']['kind']
        assert same_json_value(frame, dict(area='receipt_query', body=sent[kind]))
        lookups.append(kind)
        if kind == 'unresolved' and start_offline:
            raise RemoteDisconnected('fixture loses startup receipt lookup')
        value = p.call('team', frame)['result']
        assert same_json_value(value, dict(request=original['request'], found=True, accepted=True))
        if kind == 'unresolved' and corrupt_start:
            start_reservation.write_bytes(b'{')
        return value

    def transmit(frame, evidence, projected):
        kind = evidence['kind']
        assert kind not in sent
        number = UUID(frame['request'])
        assert number.version == 4 and str(number) == frame['request']
        assert all(original['request'] != frame['request'] for original in sent.values())
        assert same_json_value(frame, dict(
            area='integration', request=frame['request'], expected=p.status()['team']['version'],
            body=dict(op='report_replay', **fields, observation=evidence)))
        sent[kind] = deepcopy(frame)
        assert same_json_value(p.call('team', frame), dict(ok=True, result=projected))
        raise RemoteDisconnected('fixture loses POST response')

    def send_start(frame):
        transmit(frame, UNRESOLVED, unresolved)

    send_result = Mock(side_effect=lambda frame: transmit(frame, observation, terminal))

    def follow(*, allow_worker=False, send=None):
        return follow_replay(
            repo, failed, alternate, issue=fields['issue'], query=query, status=read_status,
            pilot_root=pilot_root, start=start, directory=directory, engine=engine,
            engine_sha256=engine_digest, allow_worker=allow_worker, send_result=send)

    assert arm_replay(repo, failed, alternate, issue=fields['issue'], query=query,
                      status=p.status, pilot_root=pilot_root, directory=start, send=send_start) == 'pending'
    assert set(sent) == {'unresolved'} and lookups == ['unresolved']
    start_bytes = directory_bytes(start)
    start_intent, = start.parent.glob('replay-start-*.intent')
    intent_bytes = start_intent.read_bytes()
    pending = cards(p, fields, prior, unresolved)

    with patch.object(receipts, 'run_worker', wraps=receipts.run_worker) as worker:
        lookups.clear()
        assert follow(allow_worker=True, send=send_result) == 'start_pending'
        assert lookups == ['unresolved'] and frozen(p) == pending
        assert not directory_bytes(directory) and not directory_bytes(outbox)
        worker.assert_not_called()
        send_result.assert_not_called()

        start_offline = False
        lookups.clear()
        assert follow() == 'worker_required'
        assert lookups == ['unresolved'] and frozen(p) == pending
        worker.assert_not_called()
        send_result.assert_not_called()

        if fence_fault is not None:
            worker.side_effect = AssertionError('changed startup evidence must stop before worker')
            reject_run(lambda: follow(allow_worker=True, send=send_result))
            assert fault_seen == [fence_fault]
            assert start_reservation.read_bytes() == b'{' and start_intent.read_bytes() == intent_bytes
            assert follow_intent.is_file() and not directory_bytes(outbox)
            assert not (directory / receipts.OUTCOME).exists()
            assert (directory / receipts.RESERVATION).is_file() == (fence_fault == 'status')
            assert frozen(p) == pending and snapshot(repo, source) == original_git
            assert wire([failed, revised, alternate]) == proofs
            worker.assert_not_called()
            send_result.assert_not_called()
            return

        startup_parent_entries = set(start.parent.iterdir())
        lookups.clear()
        corrupt_start = True
        try:
            reject_run(lambda: follow(allow_worker=True, send=send_result))
            assert lookups == ['unresolved'] and start_reservation.read_bytes() == b'{'
            assert not directory_bytes(directory) and not directory_bytes(outbox)
            assert set(location.iterdir()) == {directory, outbox}
            assert set(start.parent.iterdir()) == startup_parent_entries
            worker.assert_not_called()
            send_result.assert_not_called()
            assert frozen(p) == pending
        finally:
            corrupt_start = False
            start_reservation.write_bytes(start_bytes[receipts.RESERVATION])

        if deferred_result:
            lookups.clear()
            assert follow(allow_worker=True) == 'result_ready'
            assert lookups == ['unresolved'] and frozen(p) == pending
            assert set(sent) == {'unresolved'} and not directory_bytes(outbox)
            worker.assert_called_once()
            send_result.assert_not_called()
            ready_bytes = directory_bytes(directory)
            assert set(ready_bytes) == receipts.COMPLETE
            ready_intent = receipts.intent_path(directory, fields)
            ready_intent_bytes = ready_intent.read_bytes()
            binding_bytes = follow_intent.read_bytes()
            recorded_version = read_json(ready_bytes[receipts.RESERVATION])['binding']['pilot_version']
            assert p.status()['team']['version'] == recorded_version

            restart(p, stop(p), version, host_digest)
            prior = cold_audit(p, prior)
            cold_pending = cards(p, fields, prior, unresolved)
            assert cold_pending[1:3] == pending[1:3] and cold_pending[4] == pending[4]
            send_version = p.status()['team']['version']
            assert send_version > recorded_version
            lookups.clear()
            assert follow() == 'result_ready'
            assert lookups == ['unresolved'] and frozen(p) == cold_pending
            assert set(sent) == {'unresolved'} and not directory_bytes(outbox)
            worker.assert_called_once()
            send_result.assert_not_called()
            assert directory_bytes(directory) == ready_bytes
            assert ready_intent.read_bytes() == ready_intent_bytes
            assert directory_bytes(start) == start_bytes and start_intent.read_bytes() == intent_bytes
            assert follow_intent.read_bytes() == binding_bytes

            result_intent = outbox.with_name(outbox.name + '.intent')
            reject_run(lambda: relay(repo, failed, alternate, issue=fields['issue'], query=query,
                                     engine=engine, engine_sha256=engine_digest, directory=directory,
                                     outbox=outbox, pilot_root=pilot_root, status=read_status, send=send_result))
            assert not directory_bytes(outbox) and not result_intent.exists()
            assert frozen(p) == cold_pending and directory_bytes(directory) == ready_bytes
            worker.assert_called_once()
            send_result.assert_not_called()

        lookups.clear()
        assert follow(allow_worker=not deferred_result, send=send_result) == 'result_confirmed'
        assert lookups == ['unresolved', 'observed']
        worker.assert_called_once()
        send_result.assert_called_once()
        assert set(sent) == {'unresolved', 'observed'}
        before_cold = cards(p, fields, prior, terminal)
        result_bytes = directory_bytes(directory), directory_bytes(outbox)
        if deferred_result:
            assert result_bytes[0] == ready_bytes
            assert ready_intent.read_bytes() == ready_intent_bytes
            assert follow_intent.read_bytes() == binding_bytes
            reservation = outbox / receipts.RESERVATION
            intent_record = read_json(result_intent.read_bytes())
            reservation_record = read_json(reservation.read_bytes())
            assert intent_record['binding']['worker_version'] == recorded_version
            assert same_json_value(intent_record['binding'], reservation_record['binding'])
            assert reservation_record['original']['expected'] == send_version
            assert same_json_value(reservation_record['original'], sent['observed'])
        receipt_intent = receipts.intent_path(directory, fields)
        receipt_intent_bytes = receipt_intent.read_bytes()

        restart(p, stop(p), version, host_digest)
        prior = cold_audit(p, prior)
        cold = cards(p, fields, prior, terminal)
        assert cold[1:3] == before_cold[1:3] and cold[4] == before_cold[4]
        if deferred_result:
            for original_file in (result_intent, reservation):
                saved_bytes = original_file.read_bytes()
                changed = read_json(saved_bytes)
                changed['binding']['worker_version'] = send_version
                try:
                    original_file.write_bytes(wire(changed))
                    lookups.clear()
                    reject_run(lambda: follow(allow_worker=True, send=send_result))
                    assert not lookups and frozen(p) == cold
                    worker.assert_called_once()
                    send_result.assert_called_once()
                finally:
                    original_file.write_bytes(saved_bytes)
        lookups.clear()
        assert follow(allow_worker=True, send=send_result) == 'result_confirmed'
        assert lookups == ['observed']
        worker.assert_called_once()
        send_result.assert_called_once()

        preserved = location.with_name(location.name + '-preserved')
        location.rename(preserved)
        try:
            directory.mkdir(parents=True)
            outbox.mkdir()
            lookups.clear()
            reject_run(lambda: follow(allow_worker=True, send=send_result))
            assert lookups == []
            assert set(location.iterdir()) == {directory, outbox}
            assert not directory_bytes(directory) and not directory_bytes(outbox)
            worker.assert_called_once()
            send_result.assert_called_once()
            assert frozen(p) == cold
        finally:
            if location.exists():
                try:
                    if outbox.exists():
                        outbox.rmdir()
                    if directory.exists():
                        directory.rmdir()
                    location.rmdir()
                except OSError:
                    location.rename(location.with_name(location.name + '-unexpected'))
            preserved.rename(location)

    assert frozen(p) == cold
    assert result_bytes == (directory_bytes(directory), directory_bytes(outbox))
    assert receipt_intent.read_bytes() == receipt_intent_bytes
    assert directory_bytes(start) == start_bytes and start_intent.read_bytes() == intent_bytes
    assert original_git == snapshot(repo, source) and proofs == wire([failed, revised, alternate])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--expected-version', default='5.51.0', metavar='X.Y.Z')
    args = parser.parse_args()
    if (not __debug__ or not args.host.is_absolute() or not args.fixture.is_absolute()
            or not re.fullmatch(r'(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}', args.expected_version)
            or tuple(map(int, args.expected_version.split('.'))) < (5, 51, 0)):
        parser.error('assertions, absolute trusted program paths, and version 5.51.0 or later required')
    try:
        host, fixture = local_path(args.host), local_path(args.fixture)
        engine = local_path(host.with_name('workflow-batch' + host.suffix))
        programs = host, engine, fixture
        digests = [binary(path, synthetic=path == fixture) for path in programs]
        assert len(set(digests)) == 3
        with TemporaryDirectory(prefix='wr-') as temporary:
            work = Path(temporary).resolve()
            git_root = work / 'git'
            git_root.mkdir()
            material = reports(git_root, engine)
            for divergent in (True, False):
                location = work / ('different' if divergent else 'matched')
                location.mkdir()
                with isolated(host, fixture, 'pilot', digests[0]) as (p, _):
                    assert p.status()['version'] == args.expected_version
                    exercise(p, material, engine, digests[1], digests[0], args.expected_version, location,
                             divergent=divergent, fixture=fixture)
                    stop(p)
            with isolated(host, fixture, 'pilot', digests[0]) as (p, _):
                assert p.status()['version'] == args.expected_version
                unsent_start(p, material, work / 'unsent')
                stop(p)
            drift = work / 'drift'
            drift.mkdir()
            with isolated(host, fixture, 'pilot', digests[0]) as (p, _):
                assert p.status()['version'] == args.expected_version
                drift_after_reservation(p, material, engine, digests[1], drift)
                stop(p)
            with isolated(host, fixture, 'pilot', digests[0]) as (p, _):
                assert p.status()['version'] == args.expected_version
                follow_case(p, material, engine, digests[1], digests[0], args.expected_version,
                            work / 'follow')
                stop(p)
            with isolated(host, fixture, 'pilot', digests[0]) as (p, _):
                assert p.status()['version'] == args.expected_version
                follow_case(p, material, engine, digests[1], digests[0], args.expected_version,
                            work / 'follow-ready', deferred_result=True)
                stop(p)
            for point in ('packet', 'status'):
                with isolated(host, fixture, 'pilot', digests[0]) as (p, _):
                    assert p.status()['version'] == args.expected_version
                    follow_case(p, material, engine, digests[1], digests[0], args.expected_version,
                                work / f'follow-fence-{point}', fence_fault=point)
                    stop(p)
        assert [binary(path, synthetic=path == fixture) for path in programs] == digests
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.22d replay relay failed at line {line}', file=sys.stderr)
        return 1
    print('PASS S7.22d replay relay: different confirmed, matched pending, restart without resend')
    print('PASS S7.22i guarded replay: unresolved required, version drift retains reservation without worker')
    print('PASS S7.22j replay start: original receipt confirmed after restart, unsent request remains pending')
    print('PASS S7.22k replay follow: original receipt gates one worker and one result send, cold lookup only')
    print('PASS S7.22m replay result ready: cold history permits one deferred send, restart without rerun or resend')
    return 0


if __name__ == '__main__':
    sys.exit(main())
