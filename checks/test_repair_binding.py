"""Exercise local repair report binding with real temporary Git worktrees.

python -I -B -X utf8 checks/test_repair_binding.py ABS_WORKFLOW_BATCH
"""
import argparse
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import batch_git as runner


def commit(tree, name, contents):
    (tree / name).write_text(contents + '\n', encoding='ascii')
    runner.git(tree, 'add', '--', name)
    runner.git(tree, 'commit', '-qm', 'synthetic ' + name)
    return runner.git(tree, 'rev-parse', 'HEAD')


def fixture(root, engine):
    source = root / 'source'
    source.mkdir()
    runner.git(source, 'init', '-q', '-b', 'main')
    base = commit(source, 'base.txt', 'fixture base')
    lab = root / 'lab'
    repo = runner.provision(source, lab, base, [1, 2])
    passed = commit(lab / '1', 'green.txt', 'passing revision')
    failed = commit(lab / '2', 'regression.txt', 'held revision')
    batch = dict(base=base, changes=[dict(pr=1, jobs=[1], head=passed),
                                     dict(pr=2, jobs=[2], head=failed)])
    checker = root / 'checker.py'
    label = root / 'test-output.txt'
    label.write_text('first probe output', encoding='ascii')
    checker.write_text(
        "from pathlib import Path\n"
        "print(Path(__file__).with_name('test-output.txt').read_text(encoding='ascii'))\n"
        "raise SystemExit(10 if Path('regression.txt').is_file() else 0)\n",
        encoding='ascii',
    )

    def integrate():
        return runner.integrate(engine, repo, batch, checker, suite=runner.sha(checker.read_bytes()), timeout=30)

    manifest = root / 'original-batch.json'
    manifest.write_bytes(runner.wire(batch))
    out = root / 'reports'
    out.mkdir()
    args = SimpleNamespace(repo=repo, engine=engine, checker=checker, pin=runner.sha(checker.read_bytes()),
                           out=out, office=None, project=None, timeout=30)
    return source, lab, repo, batch, label, integrate, args, manifest


def ref_state(repo):
    return (runner.git(repo, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)'),
            runner.git(repo, 'worktree', 'list', '--porcelain'))


def refused(repo, destination, attempt, message):
    before = ref_state(repo)
    try:
        attempt()
    except ValueError as failure:
        assert message in str(failure), str(failure)
    else:
        raise AssertionError('unverified report was accepted for repair')
    assert not destination.exists() and ref_state(repo) == before


def cli_revise(repo, root, destination, raw):
    path = root / 'repair-input.json'
    path.write_bytes(raw)
    return subprocess.run(
        [sys.executable, '-I', '-B', '-X', 'utf8', runner.__file__, 'revise', repo, path, '2', destination],
        cwd=root, capture_output=True, timeout=20,
    )


def cli_refused(repo, root, message, raw):
    destination = root / 'rejected-cli-revision'
    before = ref_state(repo)
    result = cli_revise(repo, root, destination, raw)
    assert result.returncode != 0 and message.encode() in result.stderr
    assert not destination.exists() and ref_state(repo) == before


def replay_folder(args, root, name, identity, *, probes=None):
    out = root / name
    out.mkdir()
    if probes is not None:
        stem = identity + '.json'
        cursor = out / '.workflow-batch' / stem
        cursor.parent.mkdir()
        original = runner.read_json((args.out / '.workflow-batch' / stem).read_bytes())
        original['completed'] = None
        original['probes'] = original['probes'][:probes]
        cursor.write_bytes(runner.wire(original))
    return SimpleNamespace(**dict(vars(args), out=out))


def verify(root, engine):
    source, lab, repo, batch, label, integrate, args, manifest = fixture(root, engine)
    original_file = lab / '2' / 'regression.txt'
    original_bytes = original_file.read_bytes()
    original_text = original_file.read_text(encoding='ascii')
    assert original_text == 'held revision\n'
    assert runner.git(repo, 'cat-file', 'blob', batch['changes'][1]['head'] + ':regression.txt',
                      binary=True) == original_bytes
    original = runner.process(args, manifest)
    original_wire = runner.wire(original)
    report = original['report']
    tip, base = report['tip'], batch['base']
    assert report['passed'] == [1] and report['excluded'] == [2] and report['diagnosis'] == [[2]]
    assert tip != base
    candidate = 'refs/workflow/candidates/' + original['id']
    proof = runner.repair_ref(original['id'], report)
    assert runner.direct_ref(repo, candidate) == runner.direct_ref(repo, proof) == tip
    destination = root / 'revision'

    altered = deepcopy(report)
    old_proof = altered['attempts'][0]['proof']
    altered['attempts'][0]['proof'] = 'a' * 64 if old_proof != 'a' * 64 else 'b' * 64
    assert altered['tip'] == tip
    assert runner.batch_id(runner.normalized_batch(altered['batch']), altered['suite']) == original['id']
    refused(repo, destination, lambda: runner.revise(repo, altered, 2, destination), 'exact repair report proof')

    for ref, diagnostic in ((proof, 'exact repair report proof'), (candidate, 'original candidate')):
        runner.git(repo, 'update-ref', '--no-deref', ref, base, tip)
        refused(repo, destination, lambda: runner.revise(repo, report, 2, destination), diagnostic)
        runner.git(repo, 'update-ref', '--no-deref', '-d', ref, base)
        refused(repo, destination, lambda: runner.revise(repo, report, 2, destination), diagnostic)
        if ref == candidate:
            with patch.object(runner, 'integrate', side_effect=AssertionError('started a duplicate integration')):
                for name, probes in (('empty-cache', None), ('short-cache', 1)):
                    reopened = replay_folder(args, root, name, original['id'], probes=probes)
                    refused(repo, destination, lambda: runner.process(reopened, manifest),
                            'repair report proof survives without its original candidate')
                refused(repo, destination, lambda: runner.process(args, manifest), 'original candidate changed')
        else:
            assert runner.process(args, manifest) == original
            legacy = replay_folder(args, root, 'legacy-probe-cursor', original['id'], probes=128)
            with patch.object(runner, 'probe', side_effect=AssertionError('repeated a confirmed probe')):
                assert runner.process(legacy, manifest) == original
            assert runner.direct_ref(repo, proof) is None, 'replay backfilled the missing proof'
        # A dangling symbolic ref must not be read as either a proof or permission to recreate it.
        alias = 'refs/workflow/synthetic-alias'
        runner.git(repo, 'symbolic-ref', ref, alias)
        refused(repo, destination, lambda: runner.revise(repo, report, 2, destination), 'symbolic batch reference')
        refused(repo, destination, integrate, 'symbolic batch reference')
        assert runner.git(repo, 'symbolic-ref', '--no-recurse', ref) == alias
        runner.git(repo, 'symbolic-ref', '--delete', ref)
        runner.git(repo, 'update-ref', '--no-deref', ref, tip, '0' * len(tip))

    wrong_types = deepcopy(report)
    wrong_types['passed'] = [True]
    refused(repo, destination, lambda: runner.revise(repo, wrong_types, 2, destination), 'invalid report fields')
    for parent in (lab / '2', source, source / '.git'):
        nested = parent / 'blocked-destination'
        refused(repo, nested, lambda: runner.revise(repo, report, 2, nested), 'destination overlaps')
    cli_refused(repo, root, 'duplicate JSON field',
                b'{"id":' + json.dumps(original['id']).encode() + b',' + original_wire[1:])
    field = b'"proof":' + json.dumps(old_proof).encode()
    assert field in original_wire
    cli_refused(repo, root, 'duplicate JSON field', original_wire.replace(field, field + b',' + field, 1))
    foreign = 'c' * 64 if original['id'] != 'c' * 64 else 'd' * 64
    runner.git(repo, 'update-ref', 'refs/workflow/candidates/' + foreign, tip, '0' * len(tip))
    cli_refused(repo, root, 'wrong batch receipt identity', runner.wire(dict(original, id=foreign)))

    label.write_text('second probe output', encoding='ascii')
    alternate = integrate()
    assert alternate['id'] == original['id'] and alternate['report']['tip'] == tip
    other_ref = runner.repair_ref(alternate['id'], alternate['report'])
    assert other_ref != proof
    assert all(runner.direct_ref(repo, ref) == tip for ref in (candidate, proof, other_ref))
    revised = cli_revise(repo, root, destination, original_wire)
    assert revised.returncode == 0, revised.stderr.decode('utf-8', errors='replace')
    assert revised.stdout.decode('utf-8').splitlines() == ['A  regression.txt']
    assert runner.git(destination, 'status', '--porcelain') == 'A  regression.txt'
    assert runner.git(destination, 'rev-parse', 'HEAD') == tip
    revised_file = destination / 'regression.txt'
    assert revised_file.read_bytes() == original_bytes
    assert revised_file.read_text(encoding='ascii') == original_text
    assert runner.git(destination, 'cat-file', 'blob', ':regression.txt', binary=True) == original_bytes
    assert runner.wire(original) == original_wire
    assert runner.git(source, 'rev-parse', 'HEAD') == base and not runner.git(source, 'status', '--porcelain')
    assert runner.git(lab / '2', 'rev-parse', 'HEAD') == batch['changes'][1]['head']
    assert not runner.git(lab / '2', 'status', '--porcelain')
    assert original_file.read_bytes() == original_bytes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('engine', type=Path)
    args = parser.parse_args()
    if not __debug__ or not args.engine.is_absolute():
        parser.error('use assertions and an absolute trusted workflow-batch executable path')
    engine = args.engine.resolve(strict=True)
    if not engine.is_file():
        parser.error('workflow-batch executable not found')
    with tempfile.TemporaryDirectory(prefix='workflow-repair-proof-') as temp:
        verify(Path(temp).resolve(), engine)
    print('PASS exact diagnosed report proof, same-tip variants, malformed and missing proof refusal')


if __name__ == '__main__':
    main()
