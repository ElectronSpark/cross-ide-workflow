"""Inspect interrupted revision worktrees with real local Git and workflow-batch.

python -I -B -X utf8 checks/test_revision_inspection.py ABS_WORKFLOW_BATCH
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from tempfile import TemporaryDirectory
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import batch_git as runner
from test_repair_binding import commit, fixture


class InterruptedRevision(Exception):
    pass


def files(root, *, omit_git=False):
    contents = {}
    for directory, dirs, names in os.walk(root):
        if omit_git:
            dirs[:] = [name for name in dirs if name != '.git']
            names = [name for name in names if name != '.git']
        for name in names:
            path = Path(directory) / name
            relative = path.relative_to(root).as_posix()
            assert path.is_file() and not path.is_symlink()
            contents[relative] = runner.sha(path.read_bytes())
    return contents


def pack_fixture_refs(repo):
    runner.git(repo, '-c', 'core.longpaths=true', 'pack-refs', '--all', '--prune')


def snapshot(repo, source):
    registrations = runner.git(repo, 'worktree', 'list', '--porcelain', '-z', binary=True)
    trees = [source]
    trees.extend(Path(os.fsdecode(entry[9:])) for entry in registrations.split(b'\0')
                 if entry.startswith(b'worktree '))
    states = {}
    for tree in trees:
        index = Path(runner.git(tree, 'rev-parse', '--path-format=absolute', '--git-path', 'index'))
        states[str(tree)] = dict(
            refs=runner.git(tree, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)'),
            head=runner.git(tree, 'rev-parse', 'HEAD'),
            status=runner.git(tree, '--no-optional-locks', 'status', '--porcelain=v1',
                              '--untracked-files=all', '--ignored', '-z', binary=True),
            index=index.read_bytes() if index.is_file() else None,
            files=files(tree, omit_git=True),
        )
    return registrations, states, files(repo / '.git' / 'objects')


def check_result(result, proof, pr, state):
    assert result == dict(id=proof['id'], report_sha256=runner.report_sha256(proof['report']),
                          pr=pr, tip=proof['report']['tip'], state=state)
    assert type(result['pr']) is int


def inspect(repo, source, proof, pr, destination, state):
    before = snapshot(repo, source)
    result = runner.inspect_revision(repo, proof['report'], pr, destination, receipt_id=proof['id'])
    check_result(result, proof, pr, state)
    assert snapshot(repo, source) == before


def refusal(repo, source, proof, pr, destination, *, receipt_id=None, allow_preserve=False):
    before = snapshot(repo, source)
    try:
        observed = runner.inspect_revision(repo, proof['report'], pr, destination,
                                          receipt_id=proof['id'] if receipt_id is None else receipt_id)
    except ValueError:
        pass
    else:
        assert allow_preserve
        check_result(observed, proof, pr, 'preserve')
    assert snapshot(repo, source) == before


def interrupt_at_apply(repo, proof, pr, destination, *, after_apply):
    real_git = runner.git
    applied = []

    def interrupt(cwd, *args, **kwargs):
        if cwd == destination and args and args[0] == 'apply':
            if after_apply:
                result = real_git(cwd, *args, **kwargs)
                assert result is not None
                applied.append(True)
            raise InterruptedRevision
        return real_git(cwd, *args, **kwargs)

    with patch.object(runner, 'git', side_effect=interrupt):
        try:
            runner.revise(repo, proof['report'], pr, destination, receipt_id=proof['id'])
        except InterruptedRevision:
            pass
        else:
            raise AssertionError('the revision did not reach the Python interruption boundary')
    assert applied == ([True] if after_apply else [])
    assert destination.is_dir()


def two_failures(root, engine):
    source, lab, repo, batch, _label, _integrate, args, _manifest = fixture(root, engine)
    runner.git(repo, 'config', '--local', 'core.longpaths', 'true')
    third = lab / '3'
    runner.git(repo, 'worktree', 'add', '-b', 'ticket-3', str(third), batch['base'])
    head = commit(third, 'second-regression.txt', 'another held revision')
    batch['changes'].append(dict(pr=3, jobs=[3], head=head))
    args.checker.write_text(
        "from pathlib import Path\n"
        "raise SystemExit(10 if any(Path(name).is_file() for name in "
        "('regression.txt', 'second-regression.txt')) else 0)\n",
        encoding='ascii',
    )
    proof = runner.integrate(engine, repo, batch, args.checker,
                             suite=runner.sha(args.checker.read_bytes()), timeout=30)
    pack_fixture_refs(repo)
    assert proof['report']['passed'] == [1] and proof['report']['excluded'] == [2, 3]
    return source, lab, repo, proof


def interrupted_cases(root, engine):
    source, lab, repo, proof = two_failures(root, engine)
    baseline, staged = root / 'baseline-revision', root / 'staged-revision'
    refusal(repo, source, proof, 2, baseline, allow_preserve=True)
    interrupt_at_apply(repo, proof, 2, baseline, after_apply=False)
    interrupt_at_apply(repo, proof, 3, staged, after_apply=True)
    assert runner.git(baseline, '--no-optional-locks', 'status', '--porcelain') == ''
    assert not (baseline / 'regression.txt').exists()
    assert runner.git(staged, '--no-optional-locks', 'status', '--porcelain', binary=True).startswith(b'A ')
    assert (staged / 'second-regression.txt').read_bytes() == (lab / '3' / 'second-regression.txt').read_bytes()

    before = snapshot(repo, source)
    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(runner.inspect_revision, repo, proof['report'], pr, target,
                               receipt_id=proof['id']) for pr, target in [(2, baseline), (3, staged)]]
        check_result(futures[0].result(timeout=30), proof, 2, 'baseline')
        check_result(futures[1].result(timeout=30), proof, 3, 'staged')
    assert snapshot(repo, source) == before
    inspect(repo, source, proof, 2, baseline, 'baseline')
    inspect(repo, source, proof, 2, baseline, 'baseline')
    inspect(repo, source, proof, 3, staged, 'staged')

    manifest = root / 'report.json'
    manifest.write_bytes(runner.wire(proof))
    before = snapshot(repo, source)
    completed = subprocess.run(
        [sys.executable, '-I', '-B', '-X', 'utf8', runner.__file__, 'inspect-revision',
         repo, manifest, '3', staged], cwd=root, capture_output=True, timeout=30, check=False,
    )
    assert completed.returncode == 0
    check_result(json.loads(completed.stdout), proof, 3, 'staged')
    assert snapshot(repo, source) == before

    refusal(repo, source, proof, 2, staged, allow_preserve=True)
    refusal(repo, source, proof, 2, source, allow_preserve=True)
    bad_id = 'a' * 64 if proof['id'] != 'a' * 64 else 'b' * 64
    refusal(repo, source, proof, 2, baseline, receipt_id=bad_id)
    changed = deepcopy(proof)
    old_probe = changed['report']['attempts'][0]['proof']
    changed['report']['attempts'][0]['proof'] = 'd' * 64 if old_probe != 'd' * 64 else 'e' * 64
    refusal(repo, source, changed, 2, baseline, allow_preserve=True)
    report_ref = runner.repair_ref(proof['id'], proof['report'])
    tip = proof['report']['tip']
    runner.git(repo, 'update-ref', '--no-deref', '-d', report_ref, tip)
    refusal(repo, source, proof, 2, baseline, allow_preserve=True)
    runner.git(repo, '-c', 'core.longpaths=true', 'update-ref', '--no-deref', report_ref, tip, '0' * len(tip))
    pack_fixture_refs(repo)

    (staged / 'second-regression.txt').write_bytes(b'human change\n')
    inspect(repo, source, proof, 3, staged, 'preserve')
    (staged / 'second-regression.txt').write_bytes((lab / '3' / 'second-regression.txt').read_bytes())
    (staged / 'extra.txt').write_bytes(b'new untracked file\n')
    inspect(repo, source, proof, 3, staged, 'preserve')
    (staged / 'extra.txt').unlink()
    info = repo / '.git' / 'info'
    info.mkdir(exist_ok=True)
    with (info / 'exclude').open('ab') as rules:
        rules.write(b'\n/ignored.bin\n')
    (staged / 'ignored.bin').write_bytes(b'ignored original bytes\x00')
    assert runner.git(staged, 'check-ignore', 'ignored.bin') == 'ignored.bin'
    inspect(repo, source, proof, 3, staged, 'preserve')


def intent_to_add_and_isolated_scratch(root, engine):
    source, lab, repo, batch, _label, _integrate, args, _manifest = fixture(root, engine)
    runner.git(repo, 'config', '--local', 'core.longpaths', 'true')
    author = lab / 'empty-author'
    runner.git(repo, 'worktree', 'add', '-b', 'empty-author', str(author), batch['base'])
    (author / 'empty.txt').touch()
    runner.git(author, 'add', '--', 'empty.txt')
    runner.git(author, 'commit', '-qm', 'isolated empty-file revision')
    batch['changes'][1]['head'] = runner.git(author, 'rev-parse', 'HEAD')
    args.checker.write_text(
        "from pathlib import Path\nraise SystemExit(10 if Path('empty.txt').is_file() else 0)\n",
        encoding='ascii',
    )
    proof = runner.integrate(engine, repo, batch, args.checker,
                             suite=runner.sha(args.checker.read_bytes()), timeout=30)
    pack_fixture_refs(repo)
    assert proof['report']['passed'] == [1] and proof['report']['excluded'] == [2]

    # Preserve a substantial path depth for Windows Git, rather than redirecting
    # the target to a shorter fixture during inspection.
    long_parent = root
    for part in ('path-level-one-' + 'a' * 12, 'path-level-two-' + 'b' * 12,
                 'path-level-three-' + 'c' * 12):
        long_parent /= part
    long_parent.mkdir(parents=True)
    destination = long_parent / 'empty-revision'
    interrupt_at_apply(repo, proof, 2, destination, after_apply=False)
    assert not (destination / 'empty.txt').exists()
    inspect(repo, source, proof, 2, destination, 'baseline')

    # Exercise the environment actually read by _scratch_parent: both the
    # original repo and a registered sibling are disallowed scratch roots.
    before = snapshot(repo, source)
    forbidden = [source, repo, author, lab / '1', lab / '2', destination]
    real_mkdtemp = tempfile.mkdtemp

    def checked_mkdtemp(suffix=None, prefix=None, dir=None):
        parent = Path(tempfile.gettempdir() if dir is None else dir).resolve()
        assert not any(parent.is_relative_to(tree.resolve()) for tree in forbidden)
        return real_mkdtemp(suffix=suffix, prefix=prefix, dir=dir)

    for unsafe in (repo, author):
        overrides = dict(TMPDIR=str(unsafe), TEMP=str(unsafe), TMP=str(root.parent))
        with (patch.dict(os.environ, overrides), patch.object(tempfile, 'tempdir', str(unsafe)),
              patch.object(tempfile, 'mkdtemp', checked_mkdtemp)):
            try:
                runner.inspect_revision(repo, proof['report'], 2, destination, receipt_id=proof['id'])
            except (OSError, ValueError):
                pass
        assert snapshot(repo, source) == before

    # Intent-to-add can report the same empty blob as a genuine staged addition.
    (destination / 'empty.txt').touch()
    runner.git(destination, 'add', '-N', '--', 'empty.txt')
    promised = runner.git(destination, 'ls-files', '--stage', '--', 'empty.txt')
    assert runner.git(destination, '--no-optional-locks', 'status', '--porcelain').startswith('A empty.txt')
    inspect(repo, source, proof, 2, destination, 'preserve')
    runner.git(destination, 'add', '--', 'empty.txt')
    assert runner.git(destination, 'ls-files', '--stage', '--', 'empty.txt') == promised
    inspect(repo, source, proof, 2, destination, 'staged')


def conflict_case(root, engine):
    source, lab, repo, batch, _label, _integrate, args, _manifest = fixture(root, engine)
    runner.git(repo, 'config', '--local', 'core.longpaths', 'true')
    for number, text in ((1, 'green base change'), (2, 'conflicting base change')):
        batch['changes'][number - 1]['head'] = commit(lab / str(number), 'base.txt', text)
    proof = runner.integrate(engine, repo, batch, args.checker, suite=args.pin, timeout=30)
    pack_fixture_refs(repo)
    assert proof['report']['passed'] == [1] and proof['report']['excluded'] == [2]
    dest = root / 'unmerged-revision'
    runner.revise(repo, proof['report'], 2, dest, receipt_id=proof['id'])
    entries = runner.git(dest, 'ls-files', '-u', '--', 'base.txt').splitlines()
    assert len(entries) == 3
    assert (dest / 'base.txt').read_bytes().startswith(b'<<<<<<<')
    inspect(repo, source, proof, 2, dest, 'conflict')


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('engine', type=Path)
    args = cli.parse_args()
    if not __debug__ or not args.engine.is_absolute():
        cli.error('use assertions and an absolute trusted workflow-batch executable path')
    try:
        engine = args.engine.resolve(strict=True)
        assert engine.is_file()
        with TemporaryDirectory(prefix='workflow-revision-inspection-') as directory:
            root = Path(directory).resolve()
            for name, scenario in [('interrupted', interrupted_cases), ('conflict', conflict_case),
                                   ('itadir99', intent_to_add_and_isolated_scratch)]:
                case = root / name
                case.mkdir()
                try:
                    scenario(case, engine)
                finally:
                    failed = sys.exc_info()[0] is not None
                    fixture_repo = case / 'lab' / 'repo'
                    if (fixture_repo / '.git').is_dir():
                        try:
                            pack_fixture_refs(fixture_repo)
                        except (OSError, ValueError, subprocess.SubprocessError):
                            if not failed:
                                raise
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'Revision inspection failed at line {line}', file=sys.stderr)
        return 1
    print('PASS revision inspection: baseline, staged, conflict and preservation without writes')
    return 0


if __name__ == '__main__':
    sys.exit(main())
