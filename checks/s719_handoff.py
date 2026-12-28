"""Pair original repair plan reads with read-only revision inspection in a Pilot.

python -I -B -X utf8 checks/s719_handoff.py ABS_HOST ABS_FIXTURE [--expected-version X.Y.Z]
"""
import argparse
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import MissingRevision, git, inspect_revision, integrate, provision, sha
from repair_handoff import reconcile
from s713_backend import binary, isolated as local_path
from s715_boundary import isolated
from s719_plan import card, frozen, identity, register_items
from smoke import record, request, save
from test_revision_inspection import interrupt_at_apply, snapshot


def rejected(try_read, error):
    try:
        try_read()
    except error:
        return
    raise AssertionError('invalid or unavailable evidence was accepted')


def reports(root, engine):
    source = root / 'source'
    source.mkdir()
    git(source, 'init', '-q', '-b', 'main')
    for name in 'xyzt':
        base = save(source, name, 2)
    lab = root / 'lab'
    repo = provision(source, lab, base, [1, 2, 3, 4])
    checker = root / 'checker.py'
    checker.write_text(
        "from pathlib import Path\n"
        "x, y = [int(Path(name).read_text()) for name in 'xy']\n"
        "raise SystemExit(10 if x + y > 10 else 0)\n",
        encoding='ascii',
    )
    suite = sha(checker.read_bytes())
    changes = [
        dict(pr=pr, jobs=[pr], head=save(lab / str(pr), name, value), needs=[1] if pr == 4 else [])
        for pr, (name, value) in enumerate(zip('xyzt', (6, 6, 3, 7)), 1)
    ]
    good = integrate(engine, repo, dict(base=base, changes=changes[:1]), checker, suite=suite)
    failed = integrate(engine, repo, dict(base=base, changes=changes), checker, suite=suite)
    report = failed['report']
    assert report['diagnosis'] == [[1, 2]] and report['passed'] == [3] and report['excluded'] == [1, 2, 4]
    tip = report['tip']
    repairs = []
    for pr, name, value in [(1, 'x', 4), (2, 'y', 4), (4, 't', 7)]:
        dest = root / f'tested-repair-{pr}'
        git(repo, 'worktree', 'add', '-b', f'tested-repair-{pr}', str(dest), tip)
        repairs.append(dict(pr=pr, jobs=[pr], head=save(dest, name, value), needs=[1] if pr == 4 else []))
    full = integrate(engine, repo, dict(base=tip, changes=repairs), checker, suite=suite)
    assert full['report']['passed'] == [1, 2, 4] and not full['report']['diagnosis']
    return source, repo, good, failed, full


def handoff_case(p, git_root, engine, version, host_digest):
    source, repo, good, failed, full = reports(git_root, engine)
    destinations = {1: git_root / 'baseline-revision', 2: git_root / 'staged-revision'}
    interrupt_at_apply(repo, failed, 2, destinations[2], after_apply=True)
    before_git = snapshot(repo, source)

    register_items(p)
    assert record(p, good)['issue'] is None and record(p, failed)['issue'] == 6
    assert record(p, full)['issue'] is None
    keys = identity(p, failed)
    state = frozen(p)
    assert len(state[1]) == 6
    original_cards = {row['id']: row for row in state[2]}
    reads, inspections = [], []

    def query(message):
        assert message == dict(area='integration_query', body=dict(op='repair_plan', **keys))
        before = frozen(p)
        result = p.call('team', message)['result']
        reads.append(result)
        assert frozen(p) == before
        return result

    def inspect(pr):
        inspections.append(pr)
        before = frozen(p)
        result = inspect_revision(repo, failed['report'], pr, destinations[pr], receipt_id=failed['id'])
        assert frozen(p) == before and snapshot(repo, source) == before_git
        return result

    def must_not_inspect(_):
        raise AssertionError('history or invalid plan must not inspect a worktree')

    def expected(first, second, waiting, *, linked=None):
        return dict(**keys, linked=linked, diagnosis=[[1, 2]], affected=[1, 2],
                    dependency_only=[4], passed=[3], tip=failed['report']['tip'], changes=[
                        dict(pr=1, jobs=[1], needs=[], role='reproduce', action=first),
                        dict(pr=2, jobs=[2], needs=[], role='reproduce', action=second),
                        dict(pr=4, jobs=[4], needs=[1], role='wait_dependency', action=waiting),
                    ])

    wrong_digest = 'a' * 64 if keys['report_sha256'] != 'a' * 64 else 'b' * 64
    wrong = dict(keys, report_sha256=wrong_digest)
    refused = p.call('team', dict(area='integration_query', body=dict(op='repair_plan', **wrong)), want=409)
    assert refused['ok'] is False and 'result' not in refused
    assert frozen(p) == state

    def foreign_plan(message):
        return dict(query(message), report_sha256=wrong_digest)

    rejected(lambda: reconcile(failed, issue=6, query=foreign_plan, inspect=must_not_inspect), ValueError)
    missing = git_root / 'never-created'
    assert not missing.exists() and not missing.is_symlink()
    rejected(lambda: inspect_revision(repo, failed['report'], 1, missing,
                                      receipt_id=failed['id']), MissingRevision)

    absent_parent = git_root / 'never-created-parent'
    try:
        inspect_revision(repo, failed['report'], 1, absent_parent / 'child', receipt_id=failed['id'])
    except MissingRevision:
        raise AssertionError('missing parent is not a verified missing revision') from None
    except (ValueError, FileNotFoundError):
        pass
    else:
        raise AssertionError('path with an absent parent was accepted')
    assert not absent_parent.exists() and frozen(p) == state and snapshot(repo, source) == before_git

    def inspect_with_missing(pr):
        if pr != 1:
            return inspect(pr)
        inspections.append(pr)
        return inspect_revision(repo, failed['report'], pr, missing, receipt_id=failed['id'])

    reads.clear()
    inspections.clear()
    assert reconcile(failed, issue=6, query=query, inspect=inspect_with_missing) == expected(
        'preserve', 'review_staged', 'wait_dependency',
    )
    assert inspections == [1, 2] and len(reads) == 2 and reads[0] == reads[1]
    assert not missing.exists() and frozen(p) == state and snapshot(repo, source) == before_git

    interrupt_at_apply(repo, failed, 1, destinations[1], after_apply=False)
    before_git = snapshot(repo, source)
    try:
        inspect_revision(repo, failed['report'], 1, missing, receipt_id=failed['id'])
    except MissingRevision:
        raise AssertionError('a different path cannot hide the registered original revision') from None
    except ValueError:
        pass
    else:
        raise AssertionError('a different revision path was accepted')
    assert frozen(p) == state and snapshot(repo, source) == before_git

    reads.clear()
    inspections.clear()
    assert reconcile(failed, issue=6, query=query, inspect=inspect) == expected(
        'check_delta', 'review_staged', 'wait_dependency',
    )
    assert inspections == [1, 2] and len(reads) == 2 and reads[0] == reads[1]
    assert frozen(p) == state and snapshot(repo, source) == before_git

    reads.clear()
    assert reconcile(failed, issue=6, query=query, inspect=lambda _: None) == expected(
        'inspect', 'inspect', 'wait_dependency',
    )
    assert len(reads) == 2 and reads[0] == reads[1] and frozen(p) == state

    reads.clear()

    def unavailable_final(message):
        if reads:
            raise OSError('fixture loses access to the last original read')
        return query(message)

    rejected(lambda: reconcile(failed, issue=6, query=unavailable_final, inspect=lambda _: None), OSError)
    assert len(reads) == 1 and frozen(p) == state and snapshot(repo, source) == before_git
    reads.clear()
    inspections.clear()

    def racing_link(message):
        if reads:
            assert len(reads) == 1 and inspections == [1, 2]
            link = p.call('team', request(p, 'integration', 'link_repair', old=failed['id'],
                                         next=full['id'], issue=6, reason='isolated complete repair evidence'))
            assert link['result']['next'] == full['id']
        return query(message)

    historical = expected('history', 'history', 'history',
                          linked=dict(next=full['id'], source='controller_linked_evidence'))
    assert reconcile(failed, issue=6, query=racing_link, inspect=inspect) == historical
    assert len(reads) == 2 and reads[0]['linked'] is None and reads[1]['linked'] == historical['linked']
    after_link = frozen(p)
    assert after_link[1] == state[1] and after_link[0][0] == state[0][0] + 1
    for proof in (failed, full):
        current = card(p, proof)
        assert {key: value for key, value in current.items() if key != 'repair'} == original_cards[proof['id']]
        assert current['repair']['next'] == full['id']
    reads.clear()
    assert reconcile(failed, issue=6, query=query, inspect=must_not_inspect) == historical
    assert len(reads) == 1 and frozen(p) == after_link and snapshot(repo, source) == before_git

    p.action('stop')
    assert p.p.wait(15) == 0
    p.start()
    assert p.status()['version'] == version and p.status()['build'] == host_digest[:12]
    cold = frozen(p)
    assert cold[1:3] == after_link[1:3]
    reads.clear()
    assert reconcile(failed, issue=6, query=query, inspect=must_not_inspect) == historical
    assert len(reads) == 1 and frozen(p) == cold and snapshot(repo, source) == before_git


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--expected-version', default='5.49.0', metavar='X.Y.Z')
    args = parser.parse_args()
    if (not __debug__ or not args.exe.is_absolute() or not args.fixture.is_absolute()
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version)):
        parser.error('须启用断言，指定受信程序绝对路径和 X.Y.Z 版本')
    try:
        exe, fixture = local_path(args.exe), local_path(args.fixture)
        engine = local_path(exe.with_name('workflow-batch' + exe.suffix))
        programs = [exe, engine, fixture]
        fingerprints = [binary(path, synthetic=path == fixture) for path in programs]
        assert len(set(fingerprints)) == 3
        with TemporaryDirectory(prefix='workflow-s719-handoff-git-') as tmp:
            with isolated(exe, fixture, 'pilot', fingerprints[0]) as (p, _mode):
                assert p.status()['version'] == args.expected_version
                handoff_case(p, Path(tmp).resolve(), engine, args.expected_version, fingerprints[0])
                p.action('stop')
                assert p.p.wait(15) == 0
        assert [binary(path, synthetic=path == fixture) for path in programs] == fingerprints
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'Pilot repair handoff failed at line {line}', file=sys.stderr)
        return 1
    print('PASS Pilot repair handoff: exact report, dependency wait, link race and restart without dispatch')
    print('PASS Pilot repair handoff: missing revision preserves only its PR without writes')
    return 0


if __name__ == '__main__':
    sys.exit(main())
