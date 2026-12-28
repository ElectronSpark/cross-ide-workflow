"""S7.20c recover a saved local replay after a lost final Pilot read.

python -I -B -X utf8 checks/s720_resume.py ABS_HOST ABS_FIXTURE [--expected-version X.Y.Z]
"""
import argparse
from copy import deepcopy
from pathlib import Path
from queue import Queue
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import batch_git
from batch_git import Retryable, exclusive, read_json, report_sha256
import repair_replay_receipt as receipts
from s713_backend import binary, isolated as local_path
from s715_boundary import isolated
from s719_handoff import reports
from s719_plan import frozen
from s720_packet import bad_digest, expected, link, register_reports
from test_revision_inspection import snapshot


def expect_failure(operation, error=ValueError):
    try:
        operation()
    except error:
        return
    raise AssertionError('invalid or uncertain replay receipt accepted')


def receipt_bytes(directory):
    return {entry.name: entry.read_bytes() for entry in directory.iterdir()}


def check_cross_process_lock(path, recover):
    helper = r"""
from pathlib import Path
import sys
sys.path.insert(0, sys.argv[1])
from batch_git import exclusive
with exclusive(Path(sys.argv[2])):
    print('ready', flush=True)
    assert sys.stdin.readline() == 'release\n'
"""
    ready = Queue()
    command = [sys.executable, '-I', '-B', '-c', helper,
               str(Path(batch_git.__file__).resolve().parent), str(path)]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, text=True) as child:
        reader = Thread(target=lambda: ready.put(child.stdout.readline()), daemon=True)
        reader.start()
        try:
            assert ready.get(timeout=10) == 'ready\n'
            try:
                recover()
            except Retryable as exc:
                assert type(exc) is Retryable
            else:
                raise AssertionError('recovery accepted an independently held lock')
            child.stdin.write('release\n')
            child.stdin.flush()
            assert child.wait(timeout=10) == 0
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
            reader.join(timeout=5)


def exercise(p, source, repo, good, failed, revised, engine, digest, directory, version, host_digest):
    _, fields = register_reports(p, good, failed, revised)
    link(p, failed, revised)
    packet = expected(fields, failed, revised)
    query_frame = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    initial_git = snapshot(repo, source)
    before = frozen(p)
    query_calls = []
    worker_calls = []
    original_worker = receipts.run_worker

    def query(message):
        assert message == query_frame
        query_calls.append(message)
        result = p.call('team', message)['result']
        assert result == packet and frozen(p) == before
        return result

    def lost_final(message):
        if query_calls:
            raise OSError('fixture disconnects before the final query')
        return query(message)

    def worker(*args, **kwargs):
        assert not worker_calls
        worker_calls.append(True)
        assert (directory / receipts.RESERVATION).is_file()
        assert not (directory / receipts.OUTCOME).exists()
        return original_worker(*args, **kwargs)

    def resume(*, callback=query, location=directory, engine_digest=digest):
        return receipts.resume(repo, failed, revised, issue=6, query=callback, engine=engine,
                               engine_sha256=engine_digest, directory=location)

    with patch.object(receipts, 'run_worker', side_effect=worker):
        expect_failure(lambda: resume(callback=lost_final), (OSError, ValueError))
    assert len(query_calls) == len(worker_calls) == 1
    saved = receipt_bytes(directory)
    assert set(saved) == {receipts.LOCK, receipts.RESERVATION, receipts.OUTCOME}
    outcome = read_json(saved[receipts.OUTCOME])
    assert outcome['observed_sha256'] == fields['next_sha256']
    assert 'state' not in outcome and 'source' not in outcome
    assert frozen(p) == before and snapshot(repo, source) == initial_git
    for value in (p.access, p.token, str(repo), str(directory)):
        assert all(value.encode('utf8') not in data for data in saved.values())

    process = p.p
    p.action('stop')
    assert process.wait(15) == 0
    p.start()
    live = p.status()
    assert p.p.pid != process.pid and live['version'] == version and live['build'] == host_digest[:12]
    cold = frozen(p)
    assert cold[1:3] == before[1:3]
    before = cold
    query_calls.clear()
    result = dict(**fields, observed_sha256=fields['next_sha256'], state='matched', source='history')

    def recover(*, callback=query, location=directory):
        return receipts.recover(repo, failed, revised, issue=6, query=callback, engine=engine,
                                engine_sha256=digest, directory=location)

    with patch.object(receipts, 'run_worker', side_effect=AssertionError('original work must not run again')):
        assert resume() == result
        assert query_calls == [query_frame, query_frame]
        assert receipt_bytes(directory) == saved

        def offline(_message):
            raise OSError('fixture cannot read the current verification packet')

        expect_failure(lambda: resume(callback=offline), (OSError, ValueError))
        query_calls.clear()
        expect_failure(lambda: resume(callback=lost_final), (OSError, ValueError))
        assert query_calls == [query_frame]
        assert receipt_bytes(directory) == saved

        query_calls.clear()
        target = directory / receipts.OUTCOME

        def damaged_during_final(message):
            result = query(message)
            if len(query_calls) == 2:
                target.write_bytes(b'{broken receipt')
            return result

        try:
            expect_failure(lambda: resume(callback=damaged_during_final))
            assert query_calls == [query_frame, query_frame]
            assert target.read_bytes() == b'{broken receipt'
        finally:
            target.write_bytes(saved[receipts.OUTCOME])

        with exclusive(directory / receipts.LOCK):
            expect_failure(resume)
        assert receipt_bytes(directory) == saved

        expect_failure(lambda: resume(engine_digest=bad_digest(digest)))
        expect_failure(lambda: resume(location=repo))
        forbidden = directory.parent / 'Workflow35' / 'live'
        forbidden.mkdir(parents=True)
        expect_failure(lambda: resume(location=forbidden))
        assert not any(forbidden.iterdir())
        opposite = directory.parent / 'other-receipt'
        opposite.mkdir()
        for name, data in saved.items():
            (opposite / name).write_bytes(data)
        expect_failure(lambda: resume(location=opposite))
        assert receipt_bytes(opposite) == saved

        orphan = directory.parent / 'orphan'
        orphan.mkdir()
        orphan_files = {name: data for name, data in saved.items() if name != receipts.OUTCOME}
        for name, data in orphan_files.items():
            (orphan / name).write_bytes(data)
        expect_failure(lambda: resume(location=orphan))
        assert receipt_bytes(orphan) == orphan_files

        path = directory / receipts.OUTCOME
        bad = saved[receipts.OUTCOME].replace(fields['next_sha256'].encode(),
                                              bad_digest(fields['next_sha256']).encode(), 1)
        assert bad != saved[receipts.OUTCOME]
        try:
            path.write_bytes(bad)
            expect_failure(resume)
            assert path.read_bytes() == bad
        finally:
            path.write_bytes(saved[receipts.OUTCOME])
        assert resume() == result

    empty = directory.parent / 'empty-recovery'
    empty.mkdir()
    moved = directory.parent / 'moved-receipt'
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('recover must not run')) as forbidden_worker:
        query_calls.clear()
        assert recover() == result and query_calls == [query_frame, query_frame]
        expect_failure(lambda: recover(location=empty))
        assert not receipt_bytes(empty)
        lock_only = directory.parent / 'lock-only'
        lock_only.mkdir()
        lock_only_bytes = {receipts.LOCK: saved[receipts.LOCK]}
        (lock_only / receipts.LOCK).write_bytes(lock_only_bytes[receipts.LOCK])
        expect_failure(lambda: recover(location=lock_only))
        assert receipt_bytes(lock_only) == lock_only_bytes
        query_calls.clear()
        check_cross_process_lock(directory / receipts.LOCK, recover)
        assert receipt_bytes(directory) == saved
        query_calls.clear()
        assert recover() == result and query_calls == [query_frame, query_frame]
        expect_failure(lambda: recover(location=opposite))
        with exclusive(directory / receipts.LOCK):
            expect_failure(recover)

        directory.rename(moved)
        try:
            expect_failure(lambda: recover(location=moved))
            assert receipt_bytes(moved) == saved
        finally:
            moved.rename(directory)
        target = directory / receipts.RESERVATION
        try:
            target.write_bytes(b'{broken receipt')
            expect_failure(recover)
            assert target.read_bytes() == b'{broken receipt'
        finally:
            target.write_bytes(saved[receipts.RESERVATION])
        forbidden_worker.assert_not_called()
    assert receipt_bytes(directory) == saved

    intent = receipts.intent_path(directory, fields)
    original_intent = intent.read_bytes()
    sibling = directory.with_name('sibling-receipt')
    sibling.mkdir()
    renamed = directory.with_name('renamed-original')
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('duplicate replay')) as worker:
        directory.rename(renamed)
        directory.mkdir()
        try:
            expect_failure(resume)
            expect_failure(lambda: resume(location=sibling))
            expect_failure(lambda: recover(location=renamed))
            assert not any(directory.iterdir()) and not any(sibling.iterdir())
            assert receipt_bytes(renamed) == saved and intent.read_bytes() == original_intent
        finally:
            directory.rmdir()
            renamed.rename(directory)
        moved_intent = intent.with_name('retained-intent')
        intent.rename(moved_intent)
        try:
            expect_failure(recover)
            expect_failure(resume)
            assert not intent.exists() and moved_intent.read_bytes() == original_intent
        finally:
            moved_intent.rename(intent)

        query_calls.clear()
        def drift_intent_on_final(message):
            result = query(message)
            if len(query_calls) == 2:
                intent.write_bytes(b'{damaged intent')
            return result

        try:
            expect_failure(lambda: recover(callback=drift_intent_on_final))
            assert query_calls == [query_frame, query_frame]
            assert intent.read_bytes() == b'{damaged intent'
        finally:
            intent.write_bytes(original_intent)
        assert recover() == result and receipt_bytes(directory) == saved
        worker.assert_not_called()

    legacy = directory.parent.parent / 'legacy-parent' / 'receipt'
    legacy.mkdir(parents=True)
    legacy_binding = dict(read_json(saved[receipts.RESERVATION])['binding'])
    legacy_binding.pop('parent')
    legacy_binding.update(receipts.locations(repo, legacy))
    (legacy / receipts.LOCK).write_bytes(b'')
    receipts.persist(legacy / receipts.RESERVATION, 'reservation', legacy_binding)
    receipts.persist(legacy / receipts.OUTCOME, 'outcome', legacy_binding,
                     observed_sha256=fields['next_sha256'])
    original_legacy = receipt_bytes(legacy)
    legacy_sibling = legacy.with_name('sibling-receipt')
    legacy_sibling.mkdir()
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('legacy history cannot rerun')) as worker:
        expect_failure(lambda: resume(location=legacy_sibling))
        assert not any(legacy_sibling.iterdir())
        assert recover(location=legacy) == result
        assert resume(location=legacy) == result
        worker.assert_not_called()
    assert receipt_bytes(legacy) == original_legacy and set(legacy.parent.iterdir()) == {legacy, legacy_sibling}

    replaceable_parent = directory.parent.parent / 'replaceable-parent'
    replaceable_parent.mkdir()
    replaceable = replaceable_parent / 'replaceable'
    displaced = replaceable_parent / 'displaced'
    replaceable.mkdir()

    def replace_on_first_read(message):
        result = query(message)
        replaceable.rename(displaced)
        replaceable.mkdir()
        return result

    with patch.object(receipts, 'run_worker', side_effect=AssertionError('replaced directory must not run')):
        expect_failure(lambda: resume(callback=replace_on_first_read, location=replaceable))
    assert displaced.is_dir() and not any(displaced.iterdir()) and not any(replaceable.iterdir())

    abandoned = directory.parent.parent / 'abandoned-parent' / 'interrupted-worker'
    abandoned.mkdir(parents=True)
    with patch.object(receipts, 'run_worker', side_effect=OSError('fixture interrupts worker')) as broken_worker:
        expect_failure(lambda: resume(location=abandoned), OSError)
        broken_worker.assert_called_once()
    evidence = receipt_bytes(abandoned)
    assert set(evidence) == {receipts.LOCK, receipts.RESERVATION}
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('orphan reservation must not rerun')):
        expect_failure(lambda: resume(location=abandoned))
    assert receipt_bytes(abandoned) == evidence
    target = abandoned / receipts.RESERVATION
    query_calls.clear()

    def replace_reservation_at_final(message):
        verdict = query(message)
        if len(query_calls) == 2:
            target.write_bytes(b'{changed reservation')
        return verdict

    with patch.object(receipts, 'run_worker', side_effect=AssertionError('pending recovery must not run')) as forbidden_worker:
        assert recover(location=abandoned) == dict(**fields, source='history', state='unresolved')
        assert query_calls == [query_frame, query_frame] and receipt_bytes(abandoned) == evidence
        query_calls.clear()
        try:
            expect_failure(lambda: recover(callback=replace_reservation_at_final, location=abandoned))
            assert query_calls == [query_frame, query_frame]
            assert target.read_bytes() == b'{changed reservation'
        finally:
            target.write_bytes(evidence[receipts.RESERVATION])
        forbidden_worker.assert_not_called()
    assert receipt_bytes(abandoned) == evidence

    assert receipt_bytes(directory) == saved and frozen(p) == cold and snapshot(repo, source) == initial_git


def divergent_history(p, source, repo, good, failed, revised, engine, digest, directory, version, host_digest):
    observed = report_sha256(revised['report'])
    alternate = deepcopy(revised)
    success = next(probe for probe in alternate['report']['attempts'] if probe['outcome'] == 'passed')
    success['proof'] = bad_digest(success['proof'])
    assert alternate['id'] == revised['id'] and alternate['report']['tip'] == revised['report']['tip']
    assert report_sha256(alternate['report']) != observed
    _, fields = register_reports(p, good, failed, alternate)
    link(p, failed, alternate)
    packet = expected(fields, failed, alternate)
    frame = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    before_git = snapshot(repo, source)
    before = frozen(p)
    reads = []

    def query(message):
        assert message == frame
        reads.append(message)
        result = p.call('team', message)['result']
        assert result == packet and frozen(p) == before
        return result

    def resume():
        return receipts.resume(repo, failed, alternate, issue=6, query=query, engine=engine,
                               engine_sha256=digest, directory=directory)

    result = dict(**fields, observed_sha256=observed, state='different')
    with patch.object(receipts, 'run_worker', wraps=receipts.run_worker) as worker:
        assert resume() == dict(result, source='fresh')
        worker.assert_called_once()
    assert reads == [frame, frame] and frozen(p) == before and snapshot(repo, source) == before_git
    original = receipt_bytes(directory)
    saved = read_json(original[receipts.OUTCOME])
    assert saved['observed_sha256'] == observed and 'state' not in saved
    process = p.p
    p.action('stop')
    assert process.wait(15) == 0
    p.start()
    live = p.status()
    assert p.p.pid != process.pid and live['version'] == version and live['build'] == host_digest[:12]
    cold = frozen(p)
    assert cold[1:3] == before[1:3]
    before = cold
    reads.clear()
    with patch.object(receipts, 'run_worker', side_effect=AssertionError('divergent receipt must not rerun')):
        assert resume() == dict(result, source='history')
        assert reads == [frame, frame]
        reads.clear()
        assert receipts.recover(repo, failed, alternate, issue=6, query=query, engine=engine,
                                engine_sha256=digest, directory=directory) == dict(result, source='history')
    assert reads == [frame, frame] and receipt_bytes(directory) == original
    assert frozen(p) == cold and snapshot(repo, source) == before_git


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--expected-version', default='5.50.0', metavar='X.Y.Z')
    args = parser.parse_args()
    if (not __debug__ or not args.exe.is_absolute() or not args.fixture.is_absolute()
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version)):
        parser.error('须启用断言，指定受信程序绝对路径和 X.Y.Z 版本')
    try:
        exe, fixture = local_path(args.exe), local_path(args.fixture)
        engine = local_path(exe.with_name('workflow-batch' + exe.suffix))
        programs = [exe, engine, fixture]
        digests = [binary(path, synthetic=path == fixture) for path in programs]
        assert len(set(digests)) == 3
        with TemporaryDirectory(prefix='wr-') as temporary:
            root = Path(temporary).resolve()
            git_root = root / 'git'
            git_root.mkdir()
            directory = root / 'receipt-parent' / 'receipt'
            directory.mkdir(parents=True)
            source, repo, good, failed, revised = reports(git_root, engine)
            with isolated(exe, fixture, 'pilot', digests[0]) as (p, _):
                assert p.status()['version'] == args.expected_version
                exercise(p, source, repo, good, failed, revised, engine, digests[1],
                         directory, args.expected_version, digests[0])
                p.action('stop')
                assert p.p.wait(15) == 0
            divergent_directory = root / 'divergent-parent' / 'divergent'
            divergent_directory.mkdir(parents=True)
            with isolated(exe, fixture, 'pilot', digests[0]) as (p, _):
                assert p.status()['version'] == args.expected_version
                divergent_history(p, source, repo, good, failed, revised, engine, digests[1],
                                  divergent_directory, args.expected_version, digests[0])
                p.action('stop')
                assert p.p.wait(15) == 0
        assert [binary(path, synthetic=path == fixture) for path in programs] == digests
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'Pilot replay resume failed at line {line}', file=sys.stderr)
        return 1
    print('PASS Pilot replay receipt: lost final read, cold history and no rerun')
    print('PASS S7.20f replay intent: replaced and sibling directories cannot rerun')
    return 0


if __name__ == '__main__':
    sys.exit(main())
