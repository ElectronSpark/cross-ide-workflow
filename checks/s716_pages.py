"""Audit paged synthetic PR history using exact, local Pilot receipt queries.

python -I -B -X utf8 checks/s716_pages.py ABS_HOST [--expected-version 5.51.0]
"""
import argparse
from hashlib import sha256
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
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
        assert wrapper == dict(area='receipt_query', body=original)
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
        print(f'S7.16i 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    print('S7.16i 通过 · 33 条历史按双号分页，冷启后查到末条冲突，无重发')
    return 0


if __name__ == '__main__':
    sys.exit(main())
