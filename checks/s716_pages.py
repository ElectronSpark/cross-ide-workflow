"""Audit paged synthetic PR history using exact, local Pilot receipt queries.

python -I -B -X utf8 checks/s716_pages.py ABS_HOST [--expected-version 5.51.0]
"""
import argparse
from hashlib import sha256
import json
from multiprocessing import get_context
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
from time import monotonic
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_audit
import pr_receipt
from s4_web import trial
from s713_backend import binary, isolated as local_path, same_json_value
from s714_handoff import raw_team
from s716_inbox import projections, request, status
from s716_receipt import expected_receipt, setup
from test_revision_inspection import snapshot


PAGE_SIZE = 32
INSTANCE = 'synthetic-paged-pr-audit-fixture'


def ids(original):
    event = original['body']['event']
    return event['repo_id'], event['delivery']


def page_ids(cases):
    return [dict(repo_id=repo, delivery=delivery) for repo, delivery in (ids(case[0]) for case in cases)]


def history(p, binding, opened, key):
    def observe_envelope(event):
        return request(p, 'observe_pr', binding=key, event=event)

    accepted = observe_envelope(opened)
    raw_team(p, accepted, want=200)
    mismatch = observe_envelope(dict(opened, delivery=1100, remote_pr=binding['remote_pr'] + 1))
    raw_team(p, mismatch, want=409)
    expected_receipt(p, accepted, found=True, accepted=True)
    expected_receipt(p, mismatch, found=True, accepted=False)

    # These 31 v1 slots were synthesized locally and were never submitted.
    # The two actual POSTs above provide positive and conflicting controls.
    synthetic = []
    for repo, count in ((90, 16), (binding['repo_id'], 15)):
        for delivery in range(count, 0, -1):
            body = dict(accepted['body'], event=dict(opened, repo_id=repo, delivery=delivery))
            never_sent = dict(accepted, request=str(uuid4()), body=body)
            synthetic.append((never_sent, 'pending', None, 'unverified'))
    return [*synthetic, (mismatch, 'confirmed', False, 'conflict'), (accepted, 'confirmed', True, 'matched')]


def write_checkpoint(directory, cases):
    directory.mkdir()
    rows = {}
    for original, saved, _, _ in cases:
        repo, delivery = ids(original)
        rows[f'{repo}/{delivery}'] = dict(
            request=original['request'], envelope_sha256=sha256(pr_receipt.envelope(original)).hexdigest(),
            state=saved,
        )
    data = dict(version=1, instance_sha256=sha256(INSTANCE.encode()).hexdigest(), receipts=rows)
    (directory / pr_receipt.CHECKPOINT).write_bytes(pr_receipt.wire(data))
    (directory / pr_receipt.LOCK).write_bytes(b'1')


def read_files(directory):
    return {path.name: (path.read_bytes(), path.stat().st_mtime_ns) for path in directory.iterdir()}


def ledger(p, batch):
    team = p.status()['team']
    active = (p.path / 'ledger' / 'active').read_bytes()
    return active, status(p, batch), team['version'], team['gateway']['codex'], team['command_center']['audit']


def query_cases(p, cases, read):
    originals = [case[0] for case in cases]
    untouched = pr_receipt.wire(originals)
    queries = []

    def query(wrapper):
        original, _, accepted, _ = cases[len(queries)]
        assert same_json_value(wrapper, dict(area='receipt_query', body=original))
        result = raw_team(p, wrapper, want=200)
        expected = dict(ok=True, result=dict(request=original['request'], found=accepted is not None,
                                            accepted=accepted))
        assert same_json_value(result, expected)
        queries.append(pr_receipt.wire(wrapper['body']))
        return 200, result

    result = read(originals, query)
    assert queries == [pr_receipt.wire(original) for original in originals]
    assert pr_receipt.wire(originals) == untouched
    return result


def page_worker(connection, directory, originals, progress_file, progress_dir, hold_after_save, sweep):
    with connection:
        progress = None
        current = None
        if progress_file is not None:
            progress = json.loads(progress_file.read_bytes())
            current = pr_audit.resume(directory, INSTANCE, progress)

        def query(wrapper):
            connection.send(('query', wrapper))
            if not connection.poll(15):
                raise TimeoutError('receipt proxy did not answer')
            return connection.recv()

        if sweep:
            pending = iter(originals)
            loaded = []

            def load_original(repo_id, delivery):
                original = next(pending)
                assert ids(original) == (repo_id, delivery)
                loaded.append(original)
                return original

            result = pr_receipt.sweep_saved(directory, INSTANCE, progress_dir=progress_dir,
                                            load_original=load_original, query=query)
            assert loaded == originals
            if hold_after_save:
                hold_saved_worker(connection)
            connection.send(('done', result))
            return

        if progress_dir is None:
            updated = pr_audit.audit_next(directory, INSTANCE, originals, query=query, progress=progress)
            following = pr_audit.resume(directory, INSTANCE, updated)
        else:
            current = pr_audit.saved_page(directory, INSTANCE, progress_dir=progress_dir)
            updated = pr_audit.audit_saved(directory, INSTANCE, originals, query=query, progress_dir=progress_dir)
            if hold_after_save:
                hold_saved_worker(connection)
            following = pr_audit.saved_page(directory, INSTANCE, progress_dir=progress_dir)
        connection.send(('done', (current, updated, following)))


def hold_saved_worker(connection):
    # The parent receives a checkpoint signal without any progress or cursor.
    connection.send(('saved', None))
    connection.recv()
    raise AssertionError('parent did not terminate saved-page worker')


def separate_page(directory, originals, query, *, progress_file=None, progress_dir=None,
                  hold_after_save=False, sweep=False):
    context = get_context('spawn')
    parent, child = context.Pipe()
    worker = context.Process(target=page_worker, args=(
        child, directory, originals, progress_file, progress_dir, hold_after_save, sweep,
    ))
    with parent, child:
        worker.start()
        child.close()
        deadline = monotonic() + 60
        try:
            for _ in range(len(originals) + 1):
                if not parent.poll(max(0, deadline - monotonic())):
                    raise TimeoutError('audit page worker did not finish')
                kind, message = parent.recv()
                if kind == 'saved':
                    assert hold_after_save and message is None and worker.is_alive()
                    worker.terminate()
                    worker.join(timeout=5)
                    assert worker.exitcode not in (None, 0)
                    return None
                if kind == 'done':
                    assert not hold_after_save
                    worker.join(timeout=5)
                    assert worker.exitcode == 0
                    return message
                assert kind == 'query'
                parent.send(query(message))
            raise AssertionError('audit page worker exceeded its query budget')
        finally:
            if worker.is_alive():
                worker.terminate()
                worker.join(timeout=5)
                if worker.is_alive():
                    worker.kill()
                    worker.join(timeout=5)
            if not worker.is_alive():
                worker.close()


def results(cases):
    return [dict(identity, state=saved, conclusion=conclusion)
            for identity, (_, saved, _, conclusion) in zip(page_ids(cases), cases, strict=True)]


def reject_supplied(read, originals):
    def unexpected_query(_):
        raise AssertionError('invalid page reached the receipt transport')

    try:
        read(originals, unexpected_query)
    except ValueError:
        return
    raise AssertionError('unexpected page was accepted')


def pending_window(cases):
    accepted, = (original for original, _, decision, _ in cases if decision is True)
    repo, delivery = ids(accepted)
    assert delivery > 100 + PAGE_SIZE
    synthetic = []
    for number in range(100, 100 + PAGE_SIZE):
        body = dict(accepted['body'], event=dict(accepted['body']['event'], repo_id=repo, delivery=number))
        synthetic.append((dict(accepted, request=str(uuid4()), body=body), 'pending', None, 'unverified'))
    return [*synthetic, (accepted, 'pending', True, 'matched')]


def window_reader(directory, *, cursor=None):
    def read(originals, query):
        originals_by_id = {ids(original): original for original in originals}
        expected_ids = list(originals_by_id)
        loaded = []

        def load_original(repo_id, delivery):
            identity = repo_id, delivery
            assert identity == expected_ids[len(loaded)]
            loaded.append(identity)
            return originals_by_id[identity]

        result = pr_receipt.sweep_window(directory, INSTANCE, load_original=load_original,
                                         query=query, cursor=cursor)
        assert loaded == expected_ids
        return result

    return read


def exercise(p, engine, root, version, host_digest):
    repo, proof, binding, key, opened, _ = setup(p, engine, root)
    batch = proof['id']
    git_before = snapshot(repo, root / 'source')
    cases = history(p, binding, opened, key)
    directory = root / 'synthetic-paged-history'
    write_checkpoint(directory, cases)
    file_before = read_files(directory)
    cases.sort(key=lambda case: ids(case[0]))
    assert len(cases) == PAGE_SIZE + 1 and len(set(map(ids, (case[0] for case in cases)))) == len(cases)
    first, last = cases[:PAGE_SIZE], cases[PAGE_SIZE:]
    assert ids(first[0][0]) == (90, 1) and ids(last[0][0]) == (binding['repo_id'], 1100)
    originals_before = pr_receipt.wire([case[0] for case in cases])
    card = projections(p, batch)[key]
    assert card['state'] == 'opened' and card['deliveries'] == card['unique'] == 1
    before = ledger(p, batch)

    def legacy(originals, query):
        return pr_audit.audit(directory, INSTANCE, originals, query=query)

    def first_page(originals, query):
        return pr_audit.audit_page(directory, INSTANCE, originals, query=query)

    assert query_cases(p, first, legacy) == results(first)
    reject_supplied(legacy, [case[0] for case in cases])
    initial = pr_audit.page(directory, INSTANCE)
    cursor = initial['next_cursor']
    assert cursor is not None
    assert same_json_value(initial, dict(total=33, offset=0, ids=page_ids(first), next_cursor=cursor))
    reject_supplied(first_page, [case[0] for case in reversed(first)])
    reject_supplied(first_page, [case[0] for case in first[:-1]])
    assert same_json_value(query_cases(p, first, first_page),
                           dict(total=33, offset=0, results=results(first), next_cursor=cursor))
    assert all(row['conclusion'] != 'conflict' for row in results(first))
    assert ledger(p, batch) == before and read_files(directory) == file_before

    progress_dir = root / 'caller-progress'
    progress_dir.mkdir()
    progress_file = progress_dir / 'page.json'

    def first_process(originals, query):
        return separate_page(directory, originals, query)

    current, earlier, next_page = query_cases(p, first, first_process)
    tail_page = dict(total=33, offset=32, ids=page_ids(last), next_cursor=None)
    checkpoint = json.loads(file_before[pr_receipt.CHECKPOINT][0])
    digest = sha256(pr_receipt.wire(checkpoint)).hexdigest()
    assert current is None and same_json_value(next_page, tail_page)
    assert same_json_value(earlier, dict(version=1, snapshot=digest, total=33,
                                        results=results(first), next_cursor=cursor))
    saved_progress = pr_receipt.wire(earlier)
    progress_file.write_bytes(saved_progress)
    saved_mtime = progress_file.stat().st_mtime_ns
    assert ledger(p, batch) == before and read_files(directory) == file_before

    persisted_dir = root / 'caller-saved-progress'
    persisted_dir.mkdir()

    def save_and_interrupt(originals, query):
        return separate_page(directory, originals, query, progress_dir=persisted_dir,
                             hold_after_save=True)

    assert query_cases(p, first, save_and_interrupt) is None
    before_restart = read_files(persisted_dir)
    assert set(before_restart) == {'audit-progress.json'}
    assert same_json_value(json.loads(before_restart['audit-progress.json'][0]), earlier)
    assert progress_file.read_bytes() == saved_progress and progress_file.stat().st_mtime_ns == saved_mtime
    assert ledger(p, batch) == before and read_files(directory) == file_before

    window = root / 'synthetic-pending-window'
    window_cases = pending_window(cases)
    window_first, window_last = window_cases[:PAGE_SIZE], window_cases[PAGE_SIZE:]
    window_originals = pr_receipt.wire([case[0] for case in window_cases])
    write_checkpoint(window, window_cases)
    window_before = read_files(window)
    initial_window = query_cases(p, window_first, window_reader(window))
    window_cursor = initial_window['next_cursor']
    assert window_cursor is not None
    assert same_json_value(initial_window, dict(
        summary=dict(total=33, confirmed=0, rejected=0, pending=33, pending_ids=page_ids(window_cases)),
        missing=[], next_cursor=window_cursor,
    ))
    window_cursor_bytes = pr_receipt.wire(window_cursor)
    assert read_files(window) == window_before
    assert ledger(p, batch) == before and snapshot(repo, root / 'source') == git_before

    saved_window = root / 'synthetic-saved-window'
    sweep_progress = root / 'caller-saved-sweep-progress'
    write_checkpoint(saved_window, window_cases)
    sweep_progress.mkdir()
    saved_window_before = read_files(saved_window)

    def sweep_and_interrupt(originals, query):
        return separate_page(saved_window, originals, query, progress_dir=sweep_progress,
                             hold_after_save=True, sweep=True)

    assert query_cases(p, window_first, sweep_and_interrupt) is None
    sweep_before_restart = read_files(sweep_progress)
    assert set(sweep_before_restart) == {'sweep-progress.json'}
    persisted_sweep = json.loads(sweep_before_restart['sweep-progress.json'][0])
    assert persisted_sweep['next_cursor'] is not None
    assert same_json_value(persisted_sweep, dict(
        instance_sha256=sha256(INSTANCE.encode()).hexdigest(),
        next_cursor=persisted_sweep['next_cursor'], missing=[],
    ))
    assert read_files(saved_window) == saved_window_before
    assert ledger(p, batch) == before and snapshot(repo, root / 'source') == git_before

    stopped = p.p
    p.action('stop')
    assert stopped.wait(15) == 0
    p.start()
    live = p.status()
    assert p.p is not stopped and p.p.poll() is None and live['pid'] == p.p.pid
    assert live['version'] == version and live['build'] == host_digest[:12]
    cold = ledger(p, batch)
    assert cold[1][1:] == before[1][1:] and cold[3] == before[3]
    previous_audit, cold_audit = before[4], cold[4]
    assert same_json_value(
        {key: value for key, value in cold_audit.items() if key not in ('count', 'head')},
        {key: value for key, value in previous_audit.items() if key not in ('count', 'head')},
    )
    assert cold_audit['count'] >= previous_audit['count']
    assert (cold_audit['head'] != previous_audit['head']) == (cold_audit['count'] > previous_audit['count'])

    def last_page(originals, query):
        return pr_audit.audit_page(directory, INSTANCE, originals, query=query, cursor=cursor)

    assert same_json_value(pr_audit.page(directory, INSTANCE, cursor=cursor),
                           dict(total=33, offset=32, ids=page_ids(last), next_cursor=None))
    reject_supplied(last_page, [first[-1][0]])
    assert same_json_value(query_cases(p, last, last_page),
                           dict(total=33, offset=32, results=results(last), next_cursor=None))
    assert results(last) == [dict(repo_id=binding['repo_id'], delivery=1100, state='confirmed', conclusion='conflict')]

    def last_process(originals, query):
        return separate_page(directory, originals, query, progress_file=progress_file)

    current, completed, next_page = query_cases(p, last, last_process)
    assert same_json_value(current, tail_page) and next_page is None
    assert same_json_value(completed, dict(version=1, snapshot=digest, total=33,
                                           results=results(cases), next_cursor=None))
    assert completed['results'][:PAGE_SIZE] == earlier['results']

    def resume_saved(originals, query):
        return separate_page(directory, originals, query, progress_dir=persisted_dir)

    assert read_files(persisted_dir) == before_restart
    saved_current, saved_completed, saved_next = query_cases(p, last, resume_saved)
    assert same_json_value(saved_current, tail_page) and saved_next is None
    assert same_json_value(saved_completed, completed)
    after_resume = read_files(persisted_dir)
    assert set(after_resume) == {'audit-progress.json'}
    assert same_json_value(json.loads(after_resume['audit-progress.json'][0]), completed)

    assert pr_audit.resume(directory, INSTANCE, completed) is None
    assert progress_file.read_bytes() == saved_progress and progress_file.stat().st_mtime_ns == saved_mtime
    assert read_files(window) == window_before
    restored_cursor = json.loads(window_cursor_bytes)
    completed_window = query_cases(p, window_last, window_reader(window, cursor=restored_cursor))
    assert same_json_value(completed_window, dict(
        summary=dict(total=33, confirmed=1, rejected=0, pending=32, pending_ids=page_ids(window_first)),
        missing=[], next_cursor=None,
    ))
    expected_window = json.loads(window_before[pr_receipt.CHECKPOINT][0])
    final_original = window_last[0][0]
    final_repo, final_delivery = ids(final_original)
    expected_window['receipts'][f'{final_repo}/{final_delivery}']['state'] = 'confirmed'
    window_after = read_files(window)
    assert window_after.keys() == window_before.keys()
    assert window_after[pr_receipt.LOCK] == window_before[pr_receipt.LOCK]
    assert same_json_value(json.loads(window_after[pr_receipt.CHECKPOINT][0]), expected_window)
    assert pr_receipt.summary(window, INSTANCE) == completed_window['summary']
    assert pr_receipt.wire([case[0] for case in window_cases]) == window_originals
    assert pr_receipt.wire(restored_cursor) == window_cursor_bytes

    def resume_sweep(originals, query):
        return separate_page(saved_window, originals, query, progress_dir=sweep_progress, sweep=True)

    assert read_files(sweep_progress) == sweep_before_restart
    assert read_files(saved_window) == saved_window_before
    assert same_json_value(query_cases(p, window_last, resume_sweep), completed_window)
    saved_window_after = read_files(saved_window)
    assert saved_window_after.keys() == saved_window_before.keys()
    assert saved_window_after[pr_receipt.LOCK] == saved_window_before[pr_receipt.LOCK]
    assert same_json_value(json.loads(saved_window_after[pr_receipt.CHECKPOINT][0]), expected_window)
    assert pr_receipt.summary(saved_window, INSTANCE) == completed_window['summary']
    sweep_complete = read_files(sweep_progress)
    assert set(sweep_complete) == {'sweep-progress.json'}
    assert same_json_value(json.loads(sweep_complete['sweep-progress.json'][0]), dict(
        instance_sha256=sha256(INSTANCE.encode()).hexdigest(), next_cursor=None, missing=[],
    ))
    assert same_json_value(query_cases(p, window_first, resume_sweep), completed_window)
    assert read_files(saved_window) == saved_window_after
    sweep_next_round = read_files(sweep_progress)
    assert sweep_next_round.keys() == sweep_complete.keys()
    assert sweep_next_round['sweep-progress.json'][0] == sweep_complete['sweep-progress.json'][0]
    assert pr_receipt.wire([case[0] for case in window_cases]) == window_originals

    assert ledger(p, batch) == cold and projections(p, batch)[key] == card
    assert read_files(directory) == file_before and pr_receipt.wire([case[0] for case in cases]) == originals_before
    assert snapshot(repo, root / 'source') == git_before
    p.action('stop')
    assert p.p.wait(15) == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', type=Path)
    parser.add_argument('--expected-version', default='5.51.0')
    args = parser.parse_args()
    if (not __debug__ or not args.host.is_absolute()
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version)):
        parser.error('须启用断言并指定受信宿主绝对路径')
    try:
        host = local_path(args.host)
        engine = local_path(host.with_name('workflow-batch' + host.suffix))
        programs = {path: binary(path, synthetic=False) for path in (host, engine)}
        assert len(set(programs.values())) == 2
        with TemporaryDirectory(prefix='wr-') as directory, trial(host) as p:
            state = p.status()
            assert state['build'] == programs[host][:12] and state['version'] == args.expected_version
            exercise(p, engine, Path(directory).resolve(), args.expected_version, programs[host])
        assert all(binary(path, synthetic=False) == digest for path, digest in programs.items())
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.16q 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    print('S7.16q 通过 · 未决窗口落盘后中断，冷启只确认末条，下一轮从头查，无重发')
    return 0


if __name__ == '__main__':
    sys.exit(main())
