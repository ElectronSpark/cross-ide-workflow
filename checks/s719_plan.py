"""S7.19a read-only repair plans on real offline test batches.

python -I -B -X utf8 checks/s719_plan.py ABS_WORKFLOW ABS_S7_FIXTURE [--expected-version X.Y.Z]
"""
import argparse
from pathlib import Path
import re
import sys
import tempfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import git, integrate, sha
from s713_backend import binary, isolated as local_path
from s714_handoff import packed, raw_team
from s715_boundary import isolated
from s715_roles import waterline
from s77 import native, request
from smoke import exercise, record


def inputs(root, engine):
    good, failed, conflict, _partial, repairs = exercise(root, engine)
    repo = root / 'parallel' / 'repo'
    checker = root / 'check.py'
    pin = sha(checker.read_bytes())
    before = failed['report']['batch']
    changes = before['changes']
    last = dict(changes[3], jobs=[1], needs=[1, 3])
    overlap = integrate(engine, repo, dict(base=before['base'], changes=[*changes[:3], last]),
                        checker, suite=pin)
    assert overlap['report']['passed'] == [3] and overlap['report']['excluded'] == [1, 2, 4]
    assert overlap['report']['diagnosis'] == [[1, 2]]
    exhausted = integrate(engine, repo, dict(base=before['base'],
                          changes=[changes[0], changes[1], changes[3]]), checker, suite=pin)
    assert exhausted['report']['passed'] == [] and exhausted['report']['excluded'] == [1, 2, 4]
    assert exhausted['report']['diagnosis'] == [[1, 2]]
    assert exhausted['report']['tip'] == before['base']
    assert any(probe['prs'] == [] and probe['commit'] == before['base']
               and probe['outcome'] == 'passed' for probe in exhausted['report']['attempts'])
    return repo, good, failed, conflict, repairs[0], overlap, exhausted


def card(p, proof):
    row, = [row for row in p.status()['team']['integration'] if row['id'] == proof['id']]
    assert re.fullmatch('[0-9a-f]{64}', row['report_sha256'])
    return row


def identity(p, proof):
    row = card(p, proof)
    return dict(id=row['id'], report_sha256=row['report_sha256'], issue=row['issue'])


def frozen(p):
    state = p.status()
    gate = native(state)
    audit = state['team']['command_center']['audit']
    assert not state['busy'] and not state['issue'] and state['executor_seat']['state'] == 'free'
    assert gate['used'] == gate['codex_used'] == gate['deepseek_used'] == 0
    assert not gate['enabled'] and not gate['remaining'] and gate['pending'] is None
    assert audit['ok'] and not audit['operations'] and not any((p.path / 'runs').iterdir())
    assert all(not item['run'] and not item['attempt'] for item in state['items'])
    return waterline(p), state['items'], state['team']['integration'], audit, gate


def query(p, keys, *, actor=1, want=200):
    before = frozen(p)
    msg = dict(area='integration_query', body=dict(op='repair_plan', **keys))
    reply = p.call('team', msg, actor=actor, want=want)
    assert frozen(p) == before
    if want == 200:
        assert reply['ok'] is True
        return reply['result']
    assert reply['ok'] is False and 'result' not in reply
    return reply


def expected(proof, keys, *, affected, dependency_only, changes, linked=None):
    report = proof['report']
    by_pr = {change['pr']: change for change in report['batch']['changes']}
    rows = [dict(pr=pr, head=by_pr[pr]['head'], jobs=by_pr[pr]['jobs'], needs=needs, role=role)
            for pr, needs, role in changes]
    return dict(**keys, suite=report['suite'], tip=report['tip'], passed=report['passed'],
                diagnosis=report['diagnosis'], affected=affected, dependency_only=dependency_only,
                changes=rows, linked=linked)


def register_items(p):
    for item in range(1, 6):
        p.action('new', title=f'隔离原单{item}', detail=f'固定试合并改动{item}')


def pilot_case(p, packets):
    _repo, good, failed, conflict, full, overlap, exhausted = packets
    register_items(p)
    assert record(p, good)['issue'] is None
    assert record(p, failed)['issue'] == 6 and record(p, conflict)['issue'] == 7
    old, clash = identity(p, failed), identity(p, conflict)

    combination = [(1, [], 'reproduce'), (2, [], 'reproduce'), (4, [1], 'wait_dependency')]
    before_link = expected(failed, old, affected=[1, 2], dependency_only=[4], changes=combination)
    conflict_plan = expected(conflict, clash, affected=[1, 5], dependency_only=[],
                             changes=[(1, [], 'reproduce'), (5, [], 'reproduce')])
    assert query(p, old) == before_link
    assert query(p, clash) == conflict_plan

    p.issue(4)
    query(p, old, actor=4, want=409)
    for invalid in (
        dict(old, id='0' * 64), dict(old, id=old['id'][:12]), dict(old, issue=7),
        dict(old, issue=0), dict(old, report_sha256='0' * 64), dict(old, issue=str(old['issue'])),
        dict(old, extra=True), {'id': old['id'], 'issue': old['issue']},
        dict(identity(p, good), issue=6),
    ):
        query(p, invalid, want=409)
    before = frozen(p)
    encoded = packed(dict(area='integration_query', body=dict(op='repair_plan', **old)))
    duplicate = encoded.replace(b'"issue":6', b'"issue":6,"issue":6', 1)
    assert duplicate != encoded
    reject = raw_team(p, duplicate, want=409)
    assert reject['ok'] is False and 'result' not in reject
    wrong_op = dict(area='integration_query', body=dict(op={'repair_plan': None}, **old))
    reject = raw_team(p, wrong_op, want=409)
    assert reject['ok'] is False and 'result' not in reject
    assert frozen(p) == before

    assert record(p, full)['issue'] is None
    linked = p.call('team', request(p, 'integration', 'link_repair', old=old['id'], next=full['id'],
                                   issue=6, reason='隔离报告在原套件及原基线重测通过'))['result']
    assert linked['affected'] == [1, 2] and linked['dependency_only'] == [4]
    historical = dict(before_link, linked=dict(next=full['id'], source='controller_linked_evidence'))
    assert query(p, old) == historical
    assert query(p, clash) == conflict_plan

    assert record(p, overlap)['issue'] == 8
    overlap_key = identity(p, overlap)
    # Job 1 appears both in a reproducer and a waiting PR, but is only blamed once.
    assert query(p, overlap_key) == expected(
        overlap, overlap_key, affected=[1, 2], dependency_only=[], changes=combination,
    )
    assert record(p, exhausted)['issue'] == 9
    exhausted_key = identity(p, exhausted)
    assert query(p, exhausted_key) == expected(
        exhausted, exhausted_key, affected=[1, 2], dependency_only=[4], changes=combination,
    )
    before_restart = frozen(p)
    p.action('stop')
    assert p.p.wait(15) == 0
    p.start()
    assert p.status()['mode'] == 'pilot'
    assert query(p, old) == historical
    assert query(p, clash) == conflict_plan
    after_restart = frozen(p)
    assert after_restart[1:3] == before_restart[1:3]
    previous_audit, current_audit = before_restart[3], after_restart[3]
    assert current_audit['ok'] is True and current_audit['operations'] == []
    assert {key: value for key, value in current_audit.items() if key not in ('count', 'head')} == {
        key: value for key, value in previous_audit.items() if key not in ('count', 'head')
    }
    assert current_audit['count'] >= previous_audit['count']
    assert (current_audit['head'] != previous_audit['head']) == (
        current_audit['count'] > previous_audit['count']
    )
    assert len(p.status()['items']) == 9


def selfhost_case(p, proof):
    register_items(p)
    assert record(p, proof)['issue'] == 6
    keys = identity(p, proof)
    assert p.status()['mode'] == 'selfhost'
    denied = query(p, keys, want=409)
    assert 'Pilot' in denied['error']


def worktree_snapshot(repo):
    listing = git(repo, 'worktree', 'list', '--porcelain', '-z', binary=True)
    snapshots = {}
    for record in listing.split(b'\0'):
        if not record.startswith(b'worktree '):
            continue
        worktree = Path(record[len(b'worktree '):].decode('utf8'))
        names = git(worktree, 'ls-files', '--cached', '--others', '--exclude-standard', '-z', binary=True)
        hashes = {}
        for value in filter(None, names.split(b'\0')):
            name = value.decode('utf8')
            path = worktree / name
            assert path.is_file() and not path.is_symlink()
            hashes[name] = sha(path.read_bytes())
        status = git(worktree, 'status', '--porcelain')
        snapshots[str(worktree)] = (status, hashes)
    assert snapshots
    return listing, snapshots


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
        fingerprints = [binary(path, synthetic=path == fixture) for path in (exe, engine, fixture)]
        assert len(set(fingerprints)) == 3
        with tempfile.TemporaryDirectory(prefix='workflow-s719-git-') as tmp:
            packets = inputs(Path(tmp).resolve(), engine)
            repo = packets[0]
            references = git(repo, 'for-each-ref', '--format=%(refname) %(objectname)')
            worktrees = worktree_snapshot(repo)
            for mode in ('pilot', 'selfhost'):
                with isolated(exe, fixture, mode, fingerprints[0]) as (p, _):
                    assert p.status()['version'] == args.expected_version
                    if mode == 'pilot':
                        pilot_case(p, packets)
                    else:
                        selfhost_case(p, packets[2])
                    p.action('stop')
                    assert p.p.wait(15) == 0
                assert git(repo, 'for-each-ref', '--format=%(refname) %(objectname)') == references
                assert worktree_snapshot(repo) == worktrees and not git(repo, 'remote')
                print(f'S7.19a {mode} 通过 · 修订计划只读验证，无派发', flush=True)
        assert [binary(path, synthetic=path == fixture) for path in (exe, engine, fixture)] == fingerprints
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.19a 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
