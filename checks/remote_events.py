"""Exercise synthetic remote observations using real offline Git and workflow-batch."""
import argparse
from copy import deepcopy
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile


HERE = Path(__file__).resolve()
SUPPORT = next(parent / 'checks' for parent in HERE.parents if (parent / 'checks' / 'batch_git.py').is_file())
sys.path.insert(0, str(SUPPORT))
from batch_git import git, integrate, provision, sha


MAIN = 'refs/heads/main'
PROOF = re.compile(r'[0-9a-f]{64}\Z')


def commit(tree, name, value):
    (tree / name).write_text(value+'\n', encoding='ascii')
    git(tree, 'add', '--', name)
    git(tree, 'commit', '-qm', 'synthetic '+name)
    return git(tree, 'rev-parse', 'HEAD')


def fixture(root, engine):
    source = root / 'source'
    source.mkdir()
    git(source, 'init', '-q', '-b', 'main')
    base = commit(source, 'base.txt', 'unchanged')
    lab = root / 'lab'
    repo = provision(source, lab, base, [41, 99, 103])
    changes = [
        {'pr':10, 'jobs':[41,42], 'head':commit(lab / '41', 'feature.txt', 'selected')},
        {'pr':20, 'jobs':[99], 'head':commit(lab / '99', 'unrelated.txt', 'separate')},
        {'pr':30, 'jobs':[103], 'head':commit(lab / '103', 'regression.txt', 'fails suite')},
    ]
    checker = root / 'checker.py'
    checker.write_text("from pathlib import Path\nraise SystemExit(10 if Path('regression.txt').is_file() else 0)\n",
                       encoding='ascii')
    proof = integrate(engine, repo, {'base':base, 'changes':changes}, checker,
                      timeout=20, suite=sha(checker.read_bytes()))
    assert proof['report']['passed'] == [10, 20] and proof['report']['excluded'] == [30], 'main mode regression'
    assert git(repo, 'rev-parse', 'refs/workflow/candidates/'+proof['id']) == proof['report']['tip']

    work = root / 'synthetic-main'
    git(repo, 'worktree', 'add', '--detach', str(work), base)
    head = changes[0]['head']
    git(work, 'merge', '--no-ff', '--no-edit', head)
    merge = git(work, 'rev-parse', 'HEAD')
    parents = git(work, 'show', '-s', '--format=%P', merge).split()
    assert parents == [base, head] and merge != proof['report']['tip'], 'real two-parent fixture'
    tree = git(work, 'show', '-s', '--format=%T', merge)
    other_merge = git(repo, 'commit-tree', tree, '-p', base, '-p', head, data=b'Conflicting observation\n')
    assert other_merge != merge and git(repo, 'show', '-s', '--format=%P', other_merge).split() == parents
    return repo, proof, changes, parents, merge, other_merge


def observe(engine, repo, packet, label, *, valid=True, raw=None):
    line = json.dumps(packet, separators=(',', ':')).encode('utf-8') if raw is None else raw
    result = subprocess.run([engine, 'observe-local'], cwd=repo, input=line+b'\n', capture_output=True, timeout=20)
    if not valid:
        assert result.returncode != 0 and not result.stdout.strip(), f'{label}: invalid observation was accepted'
        return None
    assert result.returncode == 0, f'{label}: {result.stderr.decode("utf-8", errors="replace")}'
    lines = result.stdout.splitlines()
    assert len(lines) == 1, f'{label}: expected one JSON result'
    value = json.loads(lines[0])
    assert set(value) == {'synthetic','id','binding','jobs','opened','merged','unique','state'}, label
    assert value['synthetic'] is True and value['id'] == packet['id'] and PROOF.fullmatch(value['binding']), label
    assert value['binding'] != '0' * 64 and type(value['opened']) is bool and type(value['unique']) is int, label
    return value


def expected(value, *, jobs, opened, merged, unique, state):
    assert value['jobs'] == jobs and value['opened'] is opened and value['merged'] == merged, value
    assert value['unique'] == unique and value['state'] == state, value


def verify(engine, root):
    repo, proof, changes, parents, merge, other_merge = fixture(root, engine)
    base, head = parents
    binding = {'repo_id':808, 'target_ref':MAIN, 'local_pr':10, 'remote_pr':201}
    scope = {field:binding[field] for field in ('repo_id','target_ref','remote_pr')}
    opened = dict(delivery=700, **scope, base=base, head=head, merge=None, merge_parents=[])
    merged = dict(opened, delivery=701, merge=merge, merge_parents=parents)
    request = dict(proof, binding=binding, events=[opened, merged])
    before_refs = git(repo, 'for-each-ref', '--format=%(refname) %(objectname)')
    before_worktrees = git(repo, 'worktree', 'list', '--porcelain')

    first = observe(engine, repo, dict(request, events=[opened]), 'opened only')
    expected(first, jobs=[41,42], opened=True, merged=None, unique=1, state='opened')
    early = observe(engine, repo, dict(request, events=[merged]), 'merged before opened')
    expected(early, jobs=[41,42], opened=False, merged=merge, unique=1, state='awaiting_open')
    complete = observe(engine, repo, request, 'open and merge')
    expected(complete, jobs=[41,42], opened=True, merged=merge, unique=2, state='merged')
    assert first['binding'] == early['binding'] == complete['binding'], 'event order changed binding'
    for label, events in [
        ('out of order', [merged, opened]),
        ('same delivery replay', [opened, merged, opened, merged]),
        ('same facts, other delivery IDs', [dict(merged, delivery=702), opened, dict(opened, delivery=703), merged]),
    ]:
        assert observe(engine, repo, dict(request, events=events), label) == complete, label

    separate = dict(request, binding=dict(binding, local_pr=20, remote_pr=202),
                    events=[dict(opened, remote_pr=202, head=changes[1]['head'])])
    other = observe(engine, repo, separate, 'other approved ticket stays separate')
    expected(other, jobs=[99], opened=True, merged=None, unique=1, state='opened')
    assert other['binding'] != complete['binding'], 'distinct PR binding collided'
    assert 99 not in complete['jobs'] and 103 not in complete['jobs']

    rejected_events = [
        ('no facts', []),
        ('same delivery, incompatible facts', [opened, dict(merged, delivery=opened['delivery'])]),
        ('different delivery, conflicting real merge', [opened, merged, dict(merged, delivery=702, merge=other_merge)]),
        ('wrong repository', [dict(opened, repo_id=809)]),
        ('wrong branch', [dict(opened, target_ref='refs/heads/release')]),
        ('wrong remote PR', [dict(opened, remote_pr=202)]),
        ('wrong original head', [dict(opened, head=changes[1]['head'])]),
        ('wrong trial base', [dict(opened, base=changes[1]['head'])]),
        ('zero delivery', [dict(opened, delivery=0)]),
        ('missing explicit merge', [{key:value for key,value in opened.items() if key != 'merge'}]),
        ('opened carries merge parents', [dict(opened, merge_parents=parents)]),
        ('swapped git parent order', [dict(merged, merge_parents=parents[::-1])]),
        ('one git parent', [dict(merged, merge_parents=[base])]),
        ('invalid merge object', [dict(merged, merge=head)]),
    ]
    for label, events in rejected_events:
        observe(engine, repo, dict(request, events=events), label, valid=False)

    cases = [
        ('non-main binding', dict(request, binding=dict(binding, target_ref='refs/heads/release'),
                                  events=[dict(opened, target_ref='refs/heads/release')])),
        ('missing local PR', dict(request, binding=dict(binding, local_pr=999))),
        ('excluded local PR', dict(request, binding=dict(binding, local_pr=30),
                                   events=[dict(opened, head=changes[2]['head'])])),
        ('wrong report ID', dict(request, id='a'*64 if proof['id'] != 'a'*64 else 'b'*64)),
    ]
    broken = deepcopy(request)
    broken['report']['attempts'].pop()
    cases.append(('incomplete underlying report', broken))
    forged = deepcopy(request)
    forged['report']['passed'].append(30)
    cases.append(('forged original approval', forged))
    for label, value in cases:
        observe(engine, repo, value, label, valid=False)

    encoded = json.dumps(dict(request, events=[opened]), separators=(',', ':')).encode('utf-8')
    ambiguous = encoded.replace(b'"merge":null', b'"merge":null,"merge":null', 1)
    assert ambiguous != encoded
    observe(engine, repo, request, 'duplicate event field', valid=False, raw=ambiguous)
    assert observe(engine, repo, request, 'original observations remain readable') == complete
    assert git(repo, 'for-each-ref', '--format=%(refname) %(objectname)') == before_refs
    assert git(repo, 'worktree', 'list', '--porcelain') == before_worktrees and not git(repo, 'remote')
    print('PASS real two-parent Git fixture, original batch protocol, bound event replay and conflict refusal')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('engine', type=Path, help='workflow-batch executable')
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('Run with assertions enabled')
    with tempfile.TemporaryDirectory(prefix='workflow-remote-test-') as tmp:
        verify(args.engine.resolve(strict=True), Path(tmp).resolve())
