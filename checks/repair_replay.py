"""Replay one locally linked revision in an independent, disposable Git repository."""
from copy import deepcopy
from pathlib import Path
import hashlib
from http.client import HTTPException
import os
import re
import stat
import subprocess
import sys
import tempfile
import time


if __name__ == '__main__':
    sys.path.insert(0, str(Path(__file__).resolve().parent))

import batch_git as batch
from batch_revision_scan import _scratch_parent
from repair_handoff import _same


_CHECKER = (
    b'from pathlib import Path\n'
    b"x, y = [int(Path(name).read_text()) for name in 'xy']\n"
    b'raise SystemExit(10 if x + y > 10 else 0)\n'
)
_MAX_PACK = 64 * 1024 * 1024
_MAX_HEADER = 16 * 1024
_WORKER_SECONDS = 120


def _checker(suite):
    for source in (_CHECKER, _CHECKER.replace(b'\n', b'\r\n')):
        if batch.sha(source) == suite:
            return source
    raise ValueError('suite is outside the reviewed replay fixture')


def _proof(proof):
    batch.require(type(proof) is dict and set(proof) == {'id', 'report'}, 'complete local proof required')
    report = proof['report']
    digest = batch.report_sha256(report)
    spec = batch.normalized_batch(report['batch'])
    batch.check_report(proof, spec, report['suite'], report['attempts'])
    known = {row['pr'] for row in spec['changes']}
    width = len(spec['base'])
    batch.require(all(set(attempt['prs']) <= known and len(set(attempt['prs'])) == len(attempt['prs'])
                      and (attempt['commit'] is None or len(attempt['commit']) == width)
                      for attempt in report['attempts']), 'invalid report probe bindings')
    return dict(id=proof['id'], report_sha256=digest, tip=report['tip'])


def bindings(failed, revised, issue):
    """Build the request fields and independently expected packet from the local pair."""
    batch.require(type(issue) is int and 0 < issue < 2**64, 'positive original issue required')
    original, revision = _proof(failed), _proof(revised)
    old, new = failed['report'], revised['report']
    suite = old['suite']
    _checker(suite)
    batch.require(original['id'] != revision['id'] and old['diagnosis'] and old['excluded']
                  and any(row['outcome'] != 'passed' for row in old['attempts'])
                  and not new['diagnosis'] and not new['excluded'] and new['suite'] == suite
                  and len(new['attempts']) == 2
                  and new['batch']['base'] == original['tip'], 'revision does not bind the original failure')
    diagnosed = [pr for group in old['diagnosis'] for pr in group]
    blocked = set(diagnosed)
    batch.require(len(blocked) == len(diagnosed) and blocked <= set(old['excluded']),
                  'diagnosis must bind distinct excluded changes')
    for row in old['batch']['changes']:
        if blocked.intersection(row['needs']):
            blocked.add(row['pr'])
    batch.require(old['excluded'] == [row['pr'] for row in old['batch']['changes'] if row['pr'] in blocked],
                  'excluded changes must match failure dependencies')
    retained = set(old['passed'])
    excluded = [row for row in old['batch']['changes'] if row['pr'] in old['excluded']]
    revised_rows = new['batch']['changes']
    batch.require(len(excluded) == len(revised_rows), 'revision membership differs')
    seen_heads = {old['batch']['base'], original['tip'], *(row['head'] for row in old['batch']['changes'])}
    changes = []
    for previous, current in zip(excluded, revised_rows):
        batch.require(current['pr'] == previous['pr'] and current['jobs'] == previous['jobs']
                      and current['needs'] == [pr for pr in previous['needs'] if pr not in retained]
                      and current['head'] not in seen_heads, 'revision change or dependency differs')
        seen_heads.add(current['head'])
        changes.append(dict(pr=current['pr'], jobs=current['jobs'], needs=current['needs'],
                            old_head=previous['head'], new_head=current['head']))
    affected = {job for row in excluded if row['pr'] in diagnosed for job in row['jobs']}
    dependency_only = {job for row in excluded for job in row['jobs']} - affected
    fields = dict(issue=issue, id=original['id'], report_sha256=original['report_sha256'],
                  next=revision['id'], next_sha256=revision['report_sha256'])
    expected = dict(issue=issue, source='controller_linked_evidence', suite=suite, original=original,
                    revision=revision, changes=changes, diagnosis=old['diagnosis'],
                    affected=sorted(affected), dependency_only=sorted(dependency_only))
    return fields, deepcopy(expected)


def _local(path, kind):
    batch.require(isinstance(path, Path) and path.is_absolute() and path.resolve(strict=True) == path
                  and not str(path).startswith(('//', '\\\\')), 'physical absolute local path required')
    parts = tuple(part.casefold() for part in path.parts)
    batch.require(('workflow35', 'live') not in zip(parts, parts[1:]), 'use an isolated local fixture')
    for parent in path.parents:
        batch.physical(parent, stat.S_ISDIR)
    batch.physical(path, kind)
    return path


def validate_engine(engine, engine_sha256):
    batch.require(batch.digest64(engine_sha256), 'explicit local engine pin required')
    try:
        engine = _local(engine, stat.S_ISREG)
        with engine.open('rb') as stream:
            signature = stream.read(4)
            batch.require(signature.startswith(b'MZ') if os.name == 'nt' else signature == b'\x7fELF',
                          'expected a compiled local workflow-batch')
            stream.seek(0)
            batch.require(hashlib.file_digest(stream, 'sha256').hexdigest() == engine_sha256,
                          'workflow-batch digest changed')
    except OSError:
        raise ValueError('trusted workflow-batch unavailable') from None
    return engine


def _query(query, request, expected):
    try:
        result = query(deepcopy(request))
    except (OSError, HTTPException, ValueError):
        raise ValueError('verification packet unavailable') from None
    batch.require(_same(result, expected), 'verification packet does not bind the local proof pair')


def _offline(repo, deadline):
    _local(repo, stat.S_ISDIR)
    batch.physical(repo / '.git', stat.S_ISDIR)
    for path in (repo / '.git/objects', repo / '.git/refs'):
        batch.physical(path, stat.S_ISDIR)
    batch.require(not os.path.lexists(repo / '.git/objects/info/alternates')
                  and not os.path.lexists(repo / '.git/shallow')
                  and not os.path.lexists(repo / '.git/info/grafts')
                  and not batch.git(repo, 'remote', isolated=True, deadline=deadline), 'offline complete Git fixture required')


def _source(repo, expected, deadline):
    _offline(repo, deadline)
    for proof in (expected['original'], expected['revision']):
        candidate = 'refs/workflow/candidates/' + proof['id']
        batch.require(batch.direct_ref(repo, candidate, deadline, isolated=True) == proof['tip']
                      and batch.git(repo, 'rev-parse', '--verify', proof['tip'] + '^{commit}',
                                    isolated=True, deadline=deadline) == proof['tip'], 'original candidate missing or changed')
    old = expected['original']
    repair = f"refs/workflow/repair-reports/{old['id']}/{old['report_sha256']}"
    batch.require(batch.direct_ref(repo, repair, deadline, isolated=True) == old['tip'],
                  'exact original repair proof missing or changed')


def validate_source(repo, expected):
    """Check the retained candidate and repair proof references without modifying Git."""
    try:
        _source(repo, expected, time.monotonic() + 60)
    except (OSError, subprocess.SubprocessError):
        raise ValueError('local replay evidence unavailable') from None


def _fixture_tree(git, commit, objects, validated_blobs, *, complete):
    tree = git('ls-tree', '-z', '--full-tree', commit, binary=True)
    batch.require(not tree or tree.endswith(b'\0'), 'invalid fixture tree listing')
    rows = tree.split(b'\0')[:-1]
    batch.require(not complete or len(rows) == 4, 'expected only the four fixture files')
    names = set()
    for row in rows:
        metadata, name = row.split(b'\t', 1)
        mode, kind, oid = metadata.split(b' ')
        batch.require(mode == b'100644' and kind == b'blob' and name in (b'x', b'y', b'z', b't')
                      and name not in names, 'expected only regular fixture files')
        names.add(name)
        object_id = batch.oid(oid.decode('ascii'))
        if object_id in validated_blobs:
            continue
        actual_kind, size = objects.get(object_id, ('', 0))
        batch.require(actual_kind == 'blob' and 0 < size <= 10, 'fixture file exceeds decimal bounds')
        data = git('cat-file', 'blob', object_id, binary=True)
        batch.require(len(data) == size and re.fullmatch(rb'[0-9]+(?:\r?\n)?', data),
                      'fixture file must contain only decimal bytes')
        validated_blobs.add(object_id)


def _fixture_history(git, spec, excluded_tip=None):
    commits = {spec['base'], *(change['head'] for change in spec['changes'])}
    roots = ('\n'.join(dict.fromkeys([spec['base'], *(row['head'] for row in spec['changes'])]))
             + '\n').encode('ascii')
    reachable = git('rev-list', '--objects', '--no-object-names', '--stdin', data=roots).splitlines()
    batch.require(0 < len(reachable) <= 4096 and excluded_tip not in reachable,
                  'reachable replay objects include the old result or exceed the fixture limit')
    body = ('\n'.join(reachable) + '\n').encode('ascii')
    rows = git('cat-file', '--batch-check=%(objecttype) %(objectsize)', data=body).splitlines()
    batch.require(len(rows) == len(reachable), 'incomplete replay object listing')
    objects = {}
    for oid, row in zip(reachable, rows):
        kind, _, size = row.partition(' ')
        batch.require(kind in ('commit', 'tree', 'blob') and size.isdecimal(),
                      'invalid replay object type or size')
        objects[oid] = kind, int(size)
    history = [oid for oid, (kind, _) in objects.items() if kind == 'commit']
    batch.require(0 < len(history) <= 64 and commits.issubset(history)
                  and sum(size for _, size in objects.values()) <= _MAX_PACK,
                  'missing or oversized replay history')
    validated_blobs = set()
    for commit in history:
        _fixture_tree(git, commit, objects, validated_blobs, complete=commit in commits)
    return roots


def _pack(repo, spec, excluded_tip, deadline):
    def git(*args, **kwargs):
        return batch.git(repo, *args, deadline=deadline, isolated=True, **kwargs)

    roots = _fixture_history(git, spec, excluded_tip)
    payload = git('pack-objects', '--stdout', '--revs', '--no-reuse-delta', '--no-reuse-object',
                  data=roots, binary=True)
    batch.require(payload.startswith(b'PACK') and len(payload) <= _MAX_PACK, 'invalid replay object pack')
    return payload


def _run_worker(scratch, header, payload):
    environment = {key: value for key, value in os.environ.items()
                   if key.upper() in {'PATH', 'SYSTEMROOT', 'WINDIR', 'COMSPEC', 'PATHEXT'}}
    environment.update(TEMP=str(scratch), TMP=str(scratch), TMPDIR=str(scratch))
    result = subprocess.run([sys.executable, '-I', '-B', str(Path(__file__).resolve()), '--worker'],
                            input=batch.wire(header) + b'\n' + payload, cwd=scratch, env=environment,
                            capture_output=True, timeout=_WORKER_SECONDS + 20)
    batch.require(result.returncode == 0 and len(result.stdout) < 512, 'independent replay process failed')
    observed = batch.read_json(result.stdout)
    batch.require(type(observed) is dict and set(observed) == {'id', 'report_sha256'}
                  and observed['id'] == batch.batch_id(header['batch'], header['suite'])
                  and batch.digest64(observed['report_sha256']), 'invalid independent replay result')
    return observed['report_sha256']


def run_worker(repo, spec, suite, engine, engine_sha256):
    """Recompute from only the new base and heads. Return the observed full report digest."""
    spec = batch.normalized_batch(spec)
    _checker(suite)
    try:
        validate_engine(engine, engine_sha256)
        deadline = time.monotonic() + 60
        _offline(repo, deadline)
        candidate = 'refs/workflow/candidates/' + batch.batch_id(spec, suite)
        tip = batch.oid(batch.direct_ref(repo, candidate, deadline, isolated=True))
        payload = _pack(repo, spec, tip, deadline)
        rows = batch.git(repo, 'worktree', 'list', '--porcelain', '-z', binary=True,
                         isolated=True, deadline=deadline).split(b'\0\0')
        parent = _local(_scratch_parent(repo, rows), stat.S_ISDIR)
        for directory in (parent, *parent.parents):
            batch.require(not os.path.lexists(directory / '.git') and not all(
                os.path.lexists(directory / part) for part in ('HEAD', 'objects', 'refs')),
                'replay temporary directory overlaps a Git checkout or its metadata')
        header = dict(batch=spec, suite=suite, engine=str(engine), engine_sha256=engine_sha256)
        with tempfile.TemporaryDirectory(prefix='workflow-replay-', dir=parent) as directory:
            observed = _run_worker(Path(directory).resolve(strict=True), header, payload)
        validate_engine(engine, engine_sha256)
        batch.require(batch.direct_ref(repo, candidate, time.monotonic() + 60, isolated=True) == tip,
                      'revision candidate changed during replay')
        return observed
    except (OSError, subprocess.SubprocessError):
        raise ValueError('local replay evidence unavailable') from None


def replay(repo, failed, revised, *, issue, query, engine, engine_sha256):
    """Compare a locally linked report to an offline rerun. Return no signing authority."""
    fields, expected = bindings(failed, revised, issue)
    request = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    spec = dict(base=expected['original']['tip'], changes=[
        dict(pr=row['pr'], jobs=row['jobs'], needs=row['needs'], head=row['new_head'])
        for row in expected['changes']
    ])
    validate_engine(engine, engine_sha256)
    validate_source(repo, expected)
    _query(query, request, expected)
    digest = run_worker(repo, spec, expected['suite'], engine, engine_sha256)
    _query(query, request, expected)
    validate_source(repo, expected)
    return dict(**fields, observed_sha256=digest, state='matched' if digest == fields['next_sha256'] else 'different')


def _worker():
    stream = sys.stdin.buffer
    line = stream.readline(_MAX_HEADER + 1)
    batch.require(line.endswith(b'\n') and len(line) <= _MAX_HEADER, 'invalid replay input frame')
    header = batch.read_json(line)
    batch.require(type(header) is dict and set(header) == {'batch', 'suite', 'engine', 'engine_sha256'}
                  and type(header['engine']) is str, 'invalid replay input header')
    spec = batch.normalized_batch(header['batch'])
    source = _checker(header['suite'])
    engine = validate_engine(Path(header['engine']), header['engine_sha256'])
    payload = stream.read(_MAX_PACK + 1)
    batch.require(payload.startswith(b'PACK') and len(payload) <= _MAX_PACK, 'invalid replay input pack')
    root = Path.cwd().resolve(strict=True)
    batch.require(not any(root.iterdir()), 'empty disposable replay directory required')
    checker = root / 'checker.py'
    with checker.open('xb') as output:
        output.write(source)
    repo = root / 'repo'
    repo.mkdir()
    deadline = time.monotonic() + _WORKER_SECONDS
    kind = 'sha1' if len(spec['base']) == 40 else 'sha256'
    batch.git(repo, 'init', '--quiet', '--template=', f'--object-format={kind}', isolated=True, deadline=deadline)
    try:
        batch.git(repo, 'index-pack', '--stdin', data=payload, isolated=True, deadline=deadline)
        def read_git(*args, **kwargs):
            return batch.git(repo, *args, deadline=deadline, isolated=True, **kwargs)

        _fixture_history(read_git, spec)
        proof = batch.integrate(engine, repo, spec, checker, timeout=30, suite=header['suite'], deadline=deadline)
        observed = _proof(proof)
        validate_engine(engine, header['engine_sha256'])
    finally:
        batch.git(repo, 'pack-refs', '--all', '--prune', isolated=True, deadline=time.monotonic() + 10)
    return dict(id=observed['id'], report_sha256=observed['report_sha256'])


if __name__ == '__main__':
    if sys.argv[1:] != ['--worker'] or not sys.flags.isolated or not sys.dont_write_bytecode:
        sys.exit(2)
    try:
        sys.stdout.buffer.write(batch.wire(_worker()) + b'\n')
    except (OSError, ValueError, subprocess.SubprocessError):
        sys.exit(1)
