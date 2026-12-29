"""Trusted local Git adapter to workflow-batch. Never pushes, fetches a URL, or runs PR commands."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import stat
import subprocess
import sys
import tempfile
from threading import Thread
import time
import uuid
import http.client


class Retryable(ValueError):
    """A failed operation with no confirmed receipt, eligible for bounded retry."""


def remaining(limit, deadline):
    value = limit if deadline is None else min(limit, deadline - time.monotonic())
    if value <= 0:
        raise Retryable('watch deadline elapsed')
    return value


def require(value, msg):
    if not value:
        raise ValueError(msg)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def wire(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode('utf8')


def read_json(raw):
    def unique(items):
        value = dict(items)
        require(len(value) == len(items), 'duplicate JSON field')
        return value
    return json.loads(raw, object_pairs_hook=unique)


def physical(path, kind, optional=False):
    try:
        info = path.lstat()
    except FileNotFoundError:
        if optional:
            return None
        raise
    require(kind(info.st_mode) and not getattr(info, 'st_file_attributes', 0)
            & stat.FILE_ATTRIBUTE_REPARSE_POINT, 'unexpected file type: ' + path.name)
    return info


def read_regular(path, limit=1024 * 1024):
    physical(path, stat.S_ISREG)
    with path.open('rb') as stream:
        raw = stream.read(limit + 1)
    require(len(raw) <= limit, 'file too large: ' + path.name)
    return raw


@contextmanager
def exclusive(path, *, existing=False):
    original = physical(path, stat.S_ISREG, optional=not existing)
    with path.open('r+b' if existing else 'a+b') as stream:
        if existing:
            handle = os.fstat(stream.fileno())
            require((handle.st_dev, handle.st_ino) == (original.st_dev, original.st_ino),
                    'lock file changed during open')
        # Windows permits locking one byte beyond EOF. The persistent file is
        # only a lock rendezvous; its presence never denotes an active process.
        stream.seek(0)
        try:
            if os.name == 'nt':
                import msvcrt
                msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise Retryable('another batch listener owns the repository or report directory') from None
        yield


def atomic_json(target, value, replace):
    scratch = tempfile.NamedTemporaryFile(dir=target.parent, prefix='.batch-write-', delete=False)
    path = Path(scratch.name)
    try:
        with scratch:
            scratch.write(wire(value))
            scratch.flush()
            os.fsync(scratch.fileno())
        if replace:
            os.replace(path, target)
        elif os.name == 'nt':
            os.rename(path, target)
        else:
            os.link(path, target)
    finally:
        path.unlink(missing_ok=True)


def git(root, *args, data=None, conflict=False, binary=False, deadline=None, isolated=False):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', GIT_ATTR_NOSYSTEM='1',
               GIT_TERMINAL_PROMPT='0', GIT_ALLOW_PROTOCOL='file', GIT_NO_REPLACE_OBJECTS='1',
               GIT_AUTHOR_DATE='2001-01-01T00:00:00Z', GIT_COMMITTER_DATE='2001-01-01T00:00:00Z')
    safe = ()
    if isolated:
        env.update(GIT_ALLOW_PROTOCOL='', GIT_NO_LAZY_FETCH='1', GIT_OPTIONAL_LOCKS='0')
        safe = ('--no-pager', '--no-optional-locks', '-c', 'core.attributesFile=/dev/null',
                '-c', 'maintenance.auto=false', '-c', 'gc.auto=0')
    proc = subprocess.run(['git', '-c', 'core.longpaths=true', '-c', 'core.hooksPath=/dev/null', '-c', 'core.fsmonitor=false',
                           '-c', 'core.autocrlf=false', '-c', 'user.name=Integration',
                           '-c', 'user.email=fixture@example.invalid', *safe, *args], input=data, cwd=root,
                          capture_output=True, env=env, timeout=remaining(120, deadline))
    if conflict and proc.returncode == 1:
        return None
    require(proc.returncode == 0, 'Git precondition failed: '+args[0])
    return proc.stdout if binary else proc.stdout.decode('utf-8').strip()


def oid(value):
    require(type(value) is str and re.fullmatch('(?:[0-9a-f]{40}|[0-9a-f]{64})',value)
            and any(c != '0' for c in value), 'object ID')
    return value


def check_worktree_path(destination):
    # Git for Windows 2.42 can create the branch before rejecting a checkout
    # above 215 UTF-8 bytes, even with core.longpaths. Check before mutation.
    if os.name == 'nt':
        require(len(str(destination).encode('utf-8')) <= 215,
                'Git for Windows worktree destination exceeds 215 UTF-8 bytes; use a shorter path')


def check_worktree_admin(common_git_dir, destination):
    if os.name != 'nt':
        return
    # Git uses the checkout basename, then appends a decimal collision suffix.
    # This is a read-only forecast for a local repository with no concurrent
    # worktree registration or removal.
    directory = common_git_dir / 'worktrees'
    name = destination.name
    admin = directory / name
    suffix = 0
    while os.path.lexists(admin):
        suffix += 1
        admin = directory / f'{name}{suffix}'
    # On the tested Git for Windows, the admin directory consumes the native
    # UTF-16 path budget, independent of the checkout's UTF-8 limit.
    require(len(str(admin).encode('utf-16-le')) // 2 <= 249,
            'Git for Windows worktree management path exceeds 249 UTF-16 units; use a shorter path')


def check_worktree_creation(repo, destination, *, deadline=None):
    check_worktree_path(destination)
    if os.name == 'nt':
        common = git(repo, 'rev-parse', '--path-format=absolute', '--git-common-dir', deadline=deadline)
        check_worktree_admin(Path(common), destination)


def provision(source, destination, base, jobs):
    """One new offline copy, with distinct branches that agents can use concurrently."""
    require(source.is_dir() and source.resolve()==source and not destination.exists(), 'fresh lab required')
    destination = destination.resolve()
    require(not destination.is_relative_to(source) and not str(source).startswith(('//',chr(92)*2)), 'local only')
    require(0<len(jobs)<=16 and len(set(jobs))==len(jobs) and
            all(type(j) is int and j>0 for j in jobs), 'distinct jobs')
    oid(base)
    repo = destination/'repo'
    for job in jobs:
        target = destination / str(job)
        check_worktree_path(target)
        check_worktree_admin(repo / '.git', target)
    destination.mkdir()
    git(destination,'clone','--template=','--no-checkout','--no-local','--',str(source),str(repo))
    git(repo,'remote','remove','origin')
    require(git(repo,'rev-parse','--verify',base+'^{commit}')==base, 'wrong base')
    for job in jobs:
        git(repo,'worktree','add','-b','ticket-'+str(job),str(destination/str(job)),base)
    return repo


def probe(repo, base, changes, ids, checker, suite, timeout, deadline=None):
    """Assemble a prospective merge without touching any developer working tree."""
    current = base
    for pr in ids:
        head = changes[pr]
        tree = git(repo,'merge-tree','--write-tree',current,head,conflict=True,deadline=deadline)
        if tree is None:
            return dict(prs=ids, commit=None, merge=False, test=None,
                        proof=sha((current+' '+head+' conflict').encode()))
        current = oid(git(repo,'commit-tree',oid(tree),'-p',current,'-p',head,
                          data=f'Integrate local PR {pr}\n'.encode(),deadline=deadline))
    require(sha(checker.read_bytes())==suite, 'changed suite')
    with tempfile.TemporaryDirectory(prefix='integration-test-') as tmp:
        work = Path(tmp).resolve()/'snapshot'
        check_worktree_creation(repo, work, deadline=deadline)
        try:
            git(repo,'worktree','add','--detach',str(work),current,deadline=deadline)
            # Only a locally reviewed, pinned checker can choose the test commands.
            child = subprocess.run([sys.executable,'-I','-B',str(checker)],cwd=work,
                                   env={k:v for k,v in os.environ.items() if k.upper() in
                                        {'PATH','SYSTEMROOT','WINDIR','COMSPEC','TEMP','TMP','PATHEXT',
                                         'PROGRAMFILES','PROGRAMFILES(X86)','PROGRAMDATA','USERPROFILE','HOME','LOCALAPPDATA','APPDATA',
                                         'CARGO_HOME','RUSTUP_HOME','NODE_PATH'}},
                                   stdin=subprocess.DEVNULL, capture_output=True,timeout=remaining(timeout, deadline))
            if child.returncode not in (0, 10):
                raise Retryable('test environment unavailable')
            require(git(work,'rev-parse','HEAD',deadline=deadline)==current
                    and not git(work,'status','--porcelain',deadline=deadline),
                    'test changed the tested checkout')
            require(sha(checker.read_bytes())==suite,'checker changed')
            proof=sha(current.encode()+suite.encode()+bytes([child.returncode])+child.stdout+b'\0'+child.stderr)
            return dict(prs=ids,commit=current,merge=True,test=child.returncode==0,proof=proof)
        finally:
            if work.is_dir():
                git(repo,'worktree','remove','--force',str(work),deadline=time.monotonic()+10)


def normalized_batch(batch):
    def positive(n):
        return type(n) is int and 0 < n < 2**64
    require(type(batch) is dict and set(batch) == {'base', 'changes'}, 'batch shape')
    base = oid(batch['base'])
    changes = batch['changes']
    require(type(changes) is list and 0 < len(changes) <= 16, 'invalid count')
    seen, heads, rows = set(), set(), []
    for row in changes:
        require(type(row) is dict and {'pr', 'jobs', 'head'} <= set(row) <= {'pr', 'jobs', 'head', 'needs'},
                'change shape')
        pr, jobs, head, needs = row['pr'], row['jobs'], oid(row['head']), row.get('needs', [])
        require(positive(pr) and pr not in seen and head != base and head not in heads and len(head) == len(base)
                and type(jobs) is list and jobs and all(map(positive, jobs)) and len(set(jobs)) == len(jobs)
                and type(needs) is list and all(positive(n) and n in seen for n in needs)
                and len(set(needs)) == len(needs), 'invalid local batch binding')
        seen.add(pr)
        heads.add(head)
        rows.append(dict(pr=pr, jobs=jobs, head=head, needs=needs))
    require(sum(len(row['jobs']) for row in rows) <= 16, 'invalid link count')
    return dict(base=base, changes=rows)


def batch_id(batch, suite):
    # Match the field order used by Rust's Report::id.
    return sha(wire([batch, suite]))


def digest64(value):
    return isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value) and value != '0' * 64


def report_sha256(report):
    """Hash the complete Report in its Rust struct field order, including every probe."""
    def numbers(values):
        return type(values) is list and all(type(n) is int and 0 <= n < 2**64 for n in values)

    fields = ('batch', 'suite', 'attempts', 'diagnosis', 'passed', 'excluded', 'tip')
    require(type(report) is dict and set(report) == set(fields)
            and digest64(report['suite']) and type(report['attempts']) is list
            and type(report['diagnosis']) is list and all(map(numbers, report['diagnosis']))
            and numbers(report['passed']) and numbers(report['excluded']), 'invalid report fields for digest')
    normalized = {name: report[name] for name in fields}
    normalized['batch'] = normalized_batch(report['batch'])
    normalized['tip'] = oid(report['tip'])
    probe_fields = ('prs', 'outcome', 'commit', 'proof')
    probes = []
    for row in report['attempts']:
        require(type(row) is dict and set(row) == set(probe_fields)
                and numbers(row['prs']) and row['outcome'] in ('passed', 'regression', 'conflict')
                and digest64(row['proof']), 'invalid report probe fields for digest')
        if row['outcome'] == 'conflict':
            require(row['commit'] is None, 'invalid report probe commit')
        else:
            oid(row['commit'])
        probes.append({name: row[name] for name in probe_fields})
    normalized['attempts'] = probes
    return sha(wire(normalized))


def prepare(repo, batch, checker, suite, deadline=None):
    require(repo.is_dir() and repo.resolve()==repo and (repo/'.git').is_dir(), 'local repository required')
    require(not git(repo,'remote',deadline=deadline), 'use an offline copy')
    checker=checker.resolve(strict=True)
    require(not checker.is_relative_to(repo) and checker.is_file(), 'checker must be external')
    require(digest64(suite) and sha(checker.read_bytes())==suite, 'explicit suite pin required')
    base=oid(batch['base'])
    changes={c['pr']:oid(c['head']) for c in batch['changes']}
    for key in [base,*changes.values()]:
        require(git(repo,'rev-parse','--verify',key+'^{commit}',deadline=deadline)==key, 'not a local commit')
        if key!=base:
            require(git(repo,'merge-base',base,key,deadline=deadline)==base,'head must include frozen base')
    return checker, base, changes


def observation(result):
    require(type(result) is dict and set(result) == {'prs', 'commit', 'merge', 'test', 'proof'}
            and type(result['prs']) is list and all(type(pr) is int for pr in result['prs'])
            and digest64(result['proof']), 'invalid probe receipt')
    merge, test = result['merge'], result['test']
    if merge is True and type(test) is bool:
        return dict(prs=result['prs'], outcome='passed' if test else 'regression',
                    commit=oid(result['commit']), proof=result['proof'])
    require(merge is False and test is None and result['commit'] is None, 'invalid probe outcome')
    return dict(prs=result['prs'], outcome='conflict', commit=None, proof=result['proof'])


def check_report(proof, batch, suite, observed):
    require(type(proof) is dict and set(proof) == {'id', 'report'} and proof['id'] == batch_id(batch, suite),
            'wrong batch receipt identity')
    report = proof['report']
    require(type(report) is dict and set(report) == {'batch','suite','attempts','diagnosis','passed','excluded','tip'}
            and report['batch'] == batch and report['suite'] == suite and report['attempts'] == observed
            and 2 <= len(observed) <= 128 and observed[0]['prs'] == [] and observed[0]['commit'] == batch['base']
            and observed[0]['outcome'] == 'passed' and observed[-1]['outcome'] == 'passed'
            and observed[-1]['commit'] == report['tip'] and observed[-1]['prs'] == report['passed'],
            'report is not bound to local probe receipts')
    ids = [row['pr'] for row in batch['changes']]
    passed, excluded, diagnosis = (report[key] for key in ('passed', 'excluded', 'diagnosis'))
    require(type(passed) is list and type(excluded) is list and all(type(pr) is int for pr in passed + excluded)
            and sorted(passed + excluded) == sorted(ids) and passed == [pr for pr in ids if pr in passed]
            and type(diagnosis) is list and bool(diagnosis) == bool(excluded)
            and all(type(group) is list and group and all(type(pr) is int and pr in excluded for pr in group)
                    for group in diagnosis), 'invalid batch result partition')
    return oid(report['tip'])


def loose_refs_directory(repo, parts):
    directory = repo / '.git'
    physical(directory, stat.S_ISDIR)
    for part in parts:
        directory /= part
        if physical(directory, stat.S_ISDIR, optional=True) is None:
            return None
    return directory


def direct_ref(repo, ref, deadline=None, *, isolated=False):
    require(re.fullmatch(r'refs/workflow/(?:candidates/[0-9a-f]{64}|repair-reports/[0-9a-f]{64}/[0-9a-f]{64})', ref),
            'invalid batch reference path')
    parts = ref.split('/')
    directory = loose_refs_directory(repo, parts[:-1])
    if directory is not None:
        physical(directory / parts[-1], stat.S_ISREG, optional=True)
    # --no-recurse also detects symbolic refs whose destination is missing.
    require(git(repo, 'symbolic-ref', '-q', '--no-recurse', ref, conflict=True, deadline=deadline,
                isolated=isolated) is None,
            'symbolic batch reference is not allowed')
    rows = git(repo, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)',
               ref, deadline=deadline, isolated=isolated)
    if not rows:
        return None
    fields = rows.split()
    require(len(fields) == 2 and fields[0] == ref, 'expected a single direct batch reference')
    return oid(fields[1])


def repair_ref(identity, report):
    return f'refs/workflow/repair-reports/{identity}/{report_sha256(report)}'


def repair_refs_remain(repo, identity, deadline):
    namespace = 'refs/workflow/repair-reports/' + identity
    directory = loose_refs_directory(repo, namespace.split('/'))
    # Packed refs need the Git listing. A broken or dangling loose ref may be omitted there.
    return ((directory is not None and next(directory.iterdir(), None) is not None)
            or bool(git(repo, 'for-each-ref', '--format=%(refname)', namespace, deadline=deadline)))


def retain_candidate(repo, proof, tip, deadline=None):
    identity, report = proof['id'], proof['report']
    refs = [('refs/workflow/candidates/' + identity, 'unstable candidate')]
    if report['diagnosis']:
        refs.append((repair_ref(identity, report), 'unstable repair report proof'))
    updates = ['start']
    for ref, error in refs:
        current = direct_ref(repo, ref, deadline)
        require(current is None or current == tip, error)
        command = 'create' if current is None else 'verify'
        updates.extend(('option no-deref', f'{command} {ref} {tip}'))
    updates.extend(('prepare', 'commit', ''))
    git(repo, 'update-ref', '--stdin', data='\n'.join(updates).encode('ascii'), deadline=deadline)


def exchange(worker, message, timeout):
    results = Queue(maxsize=1)

    def transfer():
        try:
            worker.stdin.write(json.dumps(message)+'\n')
            worker.stdin.flush()
            results.put((worker.stdout.readline(65537), None))
        except (OSError, UnicodeError, ValueError) as exc:
            results.put((None, exc))

    Thread(target=transfer, daemon=True).start()
    try:
        line, error = results.get(timeout=timeout)
    except Empty:
        raise Retryable('engine response deadline elapsed') from None
    if error is not None:
        raise error
    require(line and len(line) <= 65536 and line.endswith('\n'), 'engine closed or returned invalid response')
    return read_json(line)


def integrate(bin_path, repo, batch, checker, timeout=240, suite=None, checkpoint=None, deadline=None,
              *, replay_candidate=False):
    """Only for trusted local revisions. The controller never executes manifest text."""
    batch = normalized_batch(batch)
    checker, base, changes = prepare(repo, batch, checker, suite, deadline)
    observed = []
    remaining(timeout, deadline)
    with subprocess.Popen([bin_path.resolve(strict=True)], text=True, encoding='utf8',
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as worker:
        try:
            message=dict(version=1, suite=suite, batch=batch)
            for _ in range(129):
                reply = exchange(worker, message, remaining(timeout, deadline))
                require(type(reply) is dict, 'invalid engine response')
                if 'report' in reply:
                    require(worker.wait(timeout=remaining(10, deadline))==0,'invalid result')
                    # Keep the candidate and the exact diagnosed report without changing developer branches.
                    tip=check_report(reply, batch, suite, observed)
                    if replay_candidate:
                        require(direct_ref(repo, 'refs/workflow/candidates/' + reply['id'], deadline) == tip,
                                'original candidate missing or changed; reconcile original')
                    else:
                        retain_candidate(repo, reply, tip, deadline)
                    return reply
                ids = reply['probe']
                require(set(reply) == {'probe'} and type(ids) is list and all(type(pr) is int and pr in changes for pr in ids)
                        and ids == [pr for pr in changes if pr in ids], 'invalid probe request')
                def run():
                    return probe(repo,base,changes,ids,checker,suite,timeout,deadline)
                message = run() if checkpoint is None else checkpoint(len(observed), ids, run)
                observed.append(observation(message))
            raise RuntimeError('probe limit')
        finally:
            if worker.poll() is None:
                worker.kill()
                worker.wait()


def revision_original(repo, report, pr, receipt_id, *, isolated=False):
    require(type(pr) is int and 0 < pr < 2**64, 'invalid revision PR')
    require(repo.is_dir() and repo.resolve() == repo and (repo / '.git').is_dir()
            and physical(repo / '.git', stat.S_ISDIR) and not git(repo, 'remote', isolated=isolated),
            'private branch only')
    digest = report_sha256(report)
    batch = normalized_batch(report['batch'])
    identity = batch_id(batch, report['suite'])
    require(receipt_id is None or (digest64(receipt_id) and receipt_id == identity),
            'wrong batch receipt identity')
    tip = check_report(dict(id=identity, report=report), batch, report['suite'], report['attempts'])
    require(report['diagnosis'] and pr in report['excluded'], 'not excluded by a diagnosed report')
    require(direct_ref(repo, 'refs/workflow/candidates/' + identity, isolated=isolated) == tip,
            'original candidate missing or changed')
    require(direct_ref(repo, f'refs/workflow/repair-reports/{identity}/{digest}', isolated=isolated) == tip,
            'exact repair report proof missing or changed; re-integrate from trusted original input')
    change = next(row for row in batch['changes'] if row['pr'] == pr)
    require(not set(change.get('needs', [])).intersection(report['excluded']), 'unresolved prerequisite')
    base, head = batch['base'], change['head']
    for commit in (base, head, tip):
        require(git(repo, 'rev-parse', '--verify', commit + '^{commit}', isolated=isolated) == commit,
                'missing original revision commit')
    return identity, digest, base, head, tip


def revision_branch(pr, tip, head):
    return f'revise-{pr}-{tip[:12]}-{head[:8]}'


def revise(repo, report, pr, destination, *, receipt_id=None):
    """Start a new branch on the successful batch; leave failed hunks for the owning agent."""
    require(isinstance(repo, Path) and isinstance(destination, Path), 'repository and destination paths required')
    repo, destination = repo.absolute(), destination.absolute()
    _, _, base, head, tip = revision_original(repo, report, pr, receipt_id)
    require(destination.resolve() == destination and destination.parent.is_dir()
            and not os.path.lexists(destination), 'fresh revision destination required')
    for parent in destination.parents:
        require(not os.path.lexists(parent / '.git')
                and not all(os.path.lexists(parent / entry) for entry in ('HEAD', 'objects', 'refs')),
                'revision destination overlaps an existing Git repository or its metadata')
    worktrees = git(repo, 'worktree', 'list', '--porcelain', '-z', binary=True)
    require(not any(destination.is_relative_to(Path(os.fsdecode(entry[9:])).resolve())
                    for entry in worktrees.split(b'\0') if entry.startswith(b'worktree ')),
            'revision destination overlaps a worktree')

    check_worktree_creation(repo, destination)
    # The original commit is not rebased or force-pushed. Restore the delta with a three-way apply.
    patch=git(repo,'diff','--no-ext-diff','--no-textconv','--binary',base,head,binary=True)
    git(repo,'worktree','add','-b',revision_branch(pr, tip, head),str(destination),tip)
    if patch:
        git(destination,'apply','--3way','--index','-',data=patch,conflict=True)
    return git(destination,'status','--porcelain')


class MissingRevision(ValueError):
    """A verified original revision has an unavailable checkout site."""

    def __init__(self, inspection):
        super().__init__('original revision checkout is missing; preserve its evidence')
        self.inspection = inspection


def _verified_missing_site(repo, destination, branch, tip):
    def present(path):
        try:
            path.lstat()
        except FileNotFoundError:
            return False
        return True

    require('..' not in destination.parts and not destination.is_relative_to(repo),
            'revision checkout must be an independent physical directory')
    for parent in reversed(destination.parents):
        physical(parent, stat.S_ISDIR)
        require(not present(parent / '.git')
                and not all(present(parent / entry) for entry in ('HEAD', 'objects', 'refs')),
                'revision destination overlaps an existing Git repository or its metadata')
    registration = git(repo, 'worktree', 'list', '--porcelain', '-z', binary=True, isolated=True)
    target = ('branch refs/heads/' + branch).encode('ascii')
    expected = ('HEAD ' + tip).encode('ascii')
    matches = 0
    for record in registration.split(b'\0\0'):
        if not record:
            continue
        fields = record.split(b'\0')
        require(fields[0].startswith(b'worktree '), 'invalid worktree registration')
        tree = Path(os.fsdecode(fields[0][9:]))
        require(tree.is_absolute(), 'invalid worktree registration path')
        if tree == destination or target in fields[1:]:
            matches += 1
            require(matches == 1 and tree == destination
                    and target in fields[1:] and expected in fields[1:],
                    'revision checkout registration differs')
        else:
            require(not destination.is_relative_to(tree), 'revision destination overlaps a worktree')


def inspect_revision(repo, report, pr, destination, *, receipt_id=None):
    """Classify an existing isolated repair checkout without writing to it."""
    require(isinstance(repo, Path) and isinstance(destination, Path), 'repository and destination paths required')
    repo, destination = repo.absolute(), destination.absolute()
    original = revision_original(repo, report, pr, receipt_id, isolated=True)
    identity, digest, base, head, tip = original
    branch = revision_branch(pr, tip, head)
    try:
        destination.lstat()
    except FileNotFoundError:
        _verified_missing_site(repo, destination, branch, tip)
        require(revision_original(repo, report, pr, receipt_id, isolated=True) == original,
                'original revision evidence changed during inspection')
        try:
            destination.lstat()
        except FileNotFoundError:
            raise MissingRevision(dict(id=identity, report_sha256=digest, pr=pr,
                                       tip=tip, state='preserve')) from None
        raise ValueError('revision checkout appeared during inspection')
    # The CLI also runs with Python -I, so make the trusted sibling module available.
    scripts = str(Path(__file__).resolve().parent)
    if not sys.path or sys.path[0] != scripts:
        sys.path.insert(0, scripts)
    from batch_revision_scan import classify

    state = classify(git, repo, destination, branch, base, head, tip)
    try:
        if revision_original(repo, report, pr, receipt_id, isolated=True) != original:
            state = 'preserve'
    except (OSError, ValueError, subprocess.SubprocessError):
        state = 'preserve'
    return dict(id=identity, report_sha256=digest, pr=pr, tip=tip, state=state)


UNPUBLISHED = object()
PUBLICATION_PENDING = {'pending': True}


def valid_issue(issue, report):
    return (type(issue) is int and 0 < issue < 2**64) if report['diagnosis'] else issue is None


def pending_publication(marker):
    return type(marker) is dict and set(marker) == {'pending'} and marker['pending'] is True


def prior_publication(state, proof, expected_issue):
    reports = state['team']['integration']
    require(type(reports) is list, 'invalid office integration status')
    matches = [row for row in reports if type(row) is dict and row.get('id') == proof['id']]
    require(len(matches) <= 1, 'ambiguous office integration record')
    if not matches:
        require(expected_issue is UNPUBLISHED, 'original office receipt missing; reconcile before any resubmission')
        return None
    report = proof['report']
    row = matches[0]
    require(digest64(row.get('report_sha256')), 'office receipt missing full report digest; reconcile original receipt')
    fields = ('batch', 'suite', 'passed', 'excluded', 'diagnosis', 'tip')
    require(row['report_sha256'] == report_sha256(report)
            and all(field in row and row[field] == report[field] for field in fields)
            and row.get('probes') == len(report['attempts'])
            and row.get('failures') == [attempt for attempt in report['attempts'] if attempt['outcome'] != 'passed']
            and 'issue' in row and valid_issue(row['issue'], report), 'office receipt conflicts with original report')
    if expected_issue is not UNPUBLISHED and not pending_publication(expected_issue):
        require(row['issue'] == expected_issue, 'office issue changed; reconcile original receipt')
    return row


def publish(home, root, proof, *, expected_issue=UNPUBLISHED, before_send=None, deadline=None):
    """Explicit local opt-in. No credential enters the test runner, arguments or evidence."""
    cfg=json.loads((home/'config.json').read_text(encoding='utf8'))
    require(root.resolve()==Path(cfg['root']).resolve() and cfg['mode'] in ('pilot','selfhost'), 'office mismatch')
    headers={'X-Workflow-Access':cfg['access'],'Origin':f"http://127.0.0.1:{cfg['port']}",
             'Content-Type':'application/json'}

    def call(endpoint, body=None):
        con=http.client.HTTPConnection('127.0.0.1', cfg['port'],timeout=remaining(30, deadline))
        try:
            con.request('GET' if body is None else 'POST','/api/'+endpoint,
                        None if body is None else json.dumps(body,separators=(',',':')).encode(),headers)
            response=con.getresponse()
            require(response.status==200,'office rejected report, retain local evidence and inspect')
            return json.load(response)
        finally:
            con.close()

    state=call('status')
    require(Path(state['root']).resolve()==root.resolve() and state['mode']==cfg['mode']
            and 'integration' in state['team'],'office binding changed')
    existing = prior_publication(state, proof, expected_issue)
    if existing is not None:
        if expected_issue is UNPUBLISHED:
            return {'issue': existing['issue'], 'unchanged': True}
        return {'issue': existing['issue']}
    headers['X-Workflow-Token']=state['token']
    body=dict(op='record', reason='已复核来源的本地专用批次，按固定套件自动回传',id=proof['id'],report=proof['report'])
    if before_send is not None:
        remaining(30, deadline)
        before_send()
    result = call('team',dict(area='integration',expected=state['team']['version'],
                            request=str(uuid.uuid4()),body=body))['result']
    require(type(result) is dict and 'issue' in result and valid_issue(result['issue'], proof['report']),
            'office acknowledgment missing or invalid')
    return result


def process(args, manifest, *, deadline=None):
    remaining(args.timeout, deadline)
    raw = read_regular(manifest, 65535)
    batch = normalized_batch(read_json(raw))
    source_repo = args.repo.resolve(strict=True)
    git_dir = physical(source_repo / '.git', stat.S_ISDIR)
    physical(args.out, stat.S_ISDIR)
    out = args.out.resolve(strict=True)
    suite = args.pin
    receipt_id = batch_id(batch, suite)
    if args.office:
        require(args.project and git(args.project, 'rev-parse', '--verify', batch['base']+'^{commit}',deadline=deadline)
                == batch['base'], 'wrong source')
    with exclusive(source_repo / '.git' / 'workflow-batch.lock'), exclusive(out / '.workflow-batch.lock'):
        checker, _, _ = prepare(source_repo, batch, args.checker, suite, deadline)
        engine = args.engine.resolve(strict=True)
        physical(engine, stat.S_ISREG)
        with engine.open('rb') as stream:
            engine_sha = hashlib.file_digest(stream, 'sha256').hexdigest()
        origin = dict(repo=str(source_repo), git=[git_dir.st_dev, git_dir.st_ino], engine=engine_sha, suite=suite)
        receipts = out / '.workflow-batch'
        receipts.mkdir(exist_ok=True)
        physical(receipts, stat.S_ISDIR)
        cursor = receipts / (receipt_id+'.json')
        target = out / (receipt_id+'.json')
        cursor_exists = physical(cursor, stat.S_ISREG, optional=True) is not None
        if cursor_exists:
            record = read_json(read_regular(cursor))
            require(type(record) is dict and set(record) == {'version','origin','manifest_sha256','batch',
                    'probes','completed','publications'} and record['version'] == 1 and record['origin'] == origin
                    and digest64(record['manifest_sha256']) and record['batch'] == batch
                    and type(record['probes']) is list and len(record['probes']) <= 128
                    and type(record['publications']) is dict, 'receipt source or format changed; retain original')
        else:
            record = dict(version=1, origin=origin, manifest_sha256=sha(raw), batch=batch,
                          probes=[], completed=None, publications={})
        completed = record['completed']
        target_exists = physical(target, stat.S_ISREG, optional=True) is not None
        ref = 'refs/workflow/candidates/'+receipt_id
        if completed is None:
            require(not target_exists, 'existing report has no verified local receipt; retain original')
            known_candidate = direct_ref(source_repo, ref, deadline)
            known_proof = repair_refs_remain(source_repo, receipt_id, deadline)
            require(not known_proof or known_candidate is not None,
                    'repair report proof survives without its original candidate; reconcile original')
            known_result = known_candidate is not None or bool(known_proof)
            if not cursor_exists:
                require(not known_result,
                        'candidate survives without local receipt; reconcile original before running probes')
                atomic_json(cursor, record, replace=False)

            def checkpoint(index, ids, run):
                probes = record['probes']
                if index < len(probes):
                    stored = probes[index]
                    require(type(stored) is dict and set(stored) == {'sha256', 'result'}
                            and sha(wire(stored['result'])) == stored['sha256'], 'stored probe receipt changed')
                    result = stored['result']
                    row = observation(result)
                    require(row['prs'] == ids, 'stored probes no longer match runner order')
                    if row['commit'] is not None:
                        require(git(source_repo, 'rev-parse', '--verify', row['commit']+'^{commit}',deadline=deadline)
                                == row['commit'], 'stored probe candidate is missing')
                    return result
                require(index == len(probes) < 128, 'invalid probe cursor')
                require(not known_result, 'candidate survives but its probe receipt is incomplete; reconcile original')
                result = run()
                require(observation(result)['prs'] == ids, 'probe result order changed')
                probes.append(dict(sha256=sha(wire(result)), result=result))
                atomic_json(cursor, record, replace=True)
                return result

            proof = integrate(engine, source_repo, batch, checker, args.timeout, suite, checkpoint, deadline,
                              replay_candidate=known_result)
            require(len(proof['report']['attempts']) == len(record['probes']), 'runner stopped before prior probes')
            completed = dict(sha256=sha(wire(proof)), proof=proof)
            record['completed'] = completed
            atomic_json(cursor, record, replace=True)
        else:
            require(type(completed) is dict and set(completed) == {'sha256', 'proof'}, 'invalid completed receipt')
            proof = completed['proof']
        require(sha(wire(proof)) == completed['sha256'], 'completed report digest changed')
        observed = []
        for item in record['probes']:
            require(type(item) is dict and set(item) == {'sha256','result'} and sha(wire(item['result'])) == item['sha256'],
                    'stored probe receipt changed')
            observed.append(observation(item['result']))
        tip = check_report(proof, batch, suite, observed)
        require(direct_ref(source_repo, ref, deadline) == tip
                and git(source_repo, 'rev-parse', '--verify', tip+'^{commit}', deadline=deadline) == tip,
                'original candidate changed')
        recorded = record['publications']
        require(all(digest64(key) and (pending_publication(issue) or valid_issue(issue, proof['report']))
                    for key, issue in recorded.items()),
                'invalid saved office receipt')
        if target_exists:
            require(sha(read_regular(target)) == completed['sha256'], 'exported report conflicts with receipt')
        else:
            atomic_json(target, proof, replace=False)
        if args.office:
            destination = sha(wire([str(args.office.resolve()), str(args.project.resolve())]))
            expected_issue = recorded.get(destination, UNPUBLISHED)
            def mark_sending():
                recorded[destination] = PUBLICATION_PENDING
                atomic_json(cursor, record, replace=True)
            result = publish(args.office,args.project,proof,expected_issue=expected_issue,
                             before_send=mark_sending,deadline=deadline)
            require(type(result) is dict and 'issue' in result and valid_issue(result['issue'], proof['report']),
                    'office acknowledgment missing or invalid')
            if expected_issue is UNPUBLISHED or pending_publication(expected_issue):
                recorded[destination] = result['issue']
                atomic_json(cursor, record, replace=True)
            else:
                require(result['issue'] == expected_issue, 'office issue changed; reconcile original receipt')
            print('office issue', recorded[destination])
    print('report',proof['id'], 'passed',proof['report']['passed'],'held',proof['report']['excluded'],flush=True)
    return proof


def watch(args):
    require(0 < args.seconds <= 86400 and args.input.is_dir() and args.out.resolve() != args.input.resolve(),
            'separate trusted inbox and bounded window required')
    end = time.monotonic() + args.seconds
    states = {}
    permanent_digests = {}
    heartbeat_enabled = getattr(args, 'heartbeat', False)
    seq = 0
    last_sent_monotonic = None
    while time.monotonic() < end:
        for path in sorted(args.input.glob('*.json')):
            if time.monotonic() >= end:
                break
            stamp = None
            digest = None
            prior = states.get(path)
            try:
                info = path.lstat()
                stamp = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)
                if prior is not None and stamp == prior[0]:
                    previous_digest = permanent_digests.get(path)
                    if (prior[1] == 'blocked' and prior[3] == float('inf')
                            and previous_digest is not None):
                        try:
                            digest = sha(read_regular(path, 65535))
                        except (OSError, ValueError):
                            continue
                        if digest == previous_digest:
                            continue
                        prior = None
                    elif time.monotonic() < prior[3]:
                        continue
                physical(path, stat.S_ISREG)
                if digest is None:
                    digest = sha(read_regular(path, 65535))
                if time.monotonic() >= end:
                    return True
                excluded = process(args, path, deadline=end)['report']['excluded']
                permanent_digests.pop(path, None)
                states[path] = (stamp, 'held' if excluded else 'done', 0, float('inf'))
            except (OSError, ValueError, RuntimeError, KeyError, TypeError,
                    subprocess.SubprocessError, http.client.HTTPException) as exc:
                same = prior is not None and stamp == prior[0] and prior[1] == 'blocked'
                attempt = prior[2] + 1 if same else 1
                retry = isinstance(exc, (Retryable, OSError, subprocess.TimeoutExpired, http.client.HTTPException)) \
                    and not isinstance(exc, PermissionError)
                if not same:
                    reason = str(exc) if isinstance(exc, (ValueError, RuntimeError)) else type(exc).__name__
                    print('blocked', json.dumps(path.name), reason, flush=True)
                next_at = time.monotonic() + min(30, 2**min(attempt - 1, 5)) if retry else float('inf')
                states[path] = (stamp, 'blocked', attempt, next_at)
                if next_at == float('inf') and digest is not None and not isinstance(exc, PermissionError):
                    permanent_digests[path] = digest
                else:
                    permanent_digests.pop(path, None)
        if heartbeat_enabled:
            seq += 1
            now_monotonic = time.monotonic()
            if now_monotonic < end and (
                last_sent_monotonic is None
                or now_monotonic - last_sent_monotonic >= 30
            ):
                print('heartbeat', int(time.time()), seq, flush=True)
                last_sent_monotonic = now_monotonic
        time.sleep(min(1, max(0, end - time.monotonic())))
    return any(value[1] != 'done' for value in states.values())


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    sub=parser.add_subparsers(dest='op',required=True)
    branch=sub.add_parser('branches')
    branch.add_argument('source',type=Path)
    branch.add_argument('destination',type=Path)
    branch.add_argument('base')
    branch.add_argument('jobs',nargs='+',type=int)
    for op in ('revise', 'inspect-revision'):
        repair=sub.add_parser(op)
        repair.add_argument('repo',type=Path)
        repair.add_argument('report',type=Path)
        repair.add_argument('pr',type=int)
        repair.add_argument('destination',type=Path)
    for op in ['run','watch']:
        run=sub.add_parser(op)
        for name in ['repo','engine','checker','input','out']:
            run.add_argument('--'+name,required=True,type=Path)
        run.add_argument('--pin',required=True)
        run.add_argument('--timeout',type=int,default=1200)
        run.add_argument('--office',type=Path)
        run.add_argument('--project',type=Path)
        if op=='watch':
            run.add_argument('--seconds',type=int,required=True)
            run.add_argument('--heartbeat',action='store_true')
    args=parser.parse_args()
    if args.op=='branches':
        provision(args.source.resolve(),args.destination.resolve(),args.base,args.jobs)
    elif args.op in ('revise', 'inspect-revision'):
        proof = read_json(read_regular(args.report))
        require(type(proof) is dict and set(proof) == {'id', 'report'} and digest64(proof['id']),
                'invalid batch receipt envelope')
        if args.op == 'inspect-revision':
            result = inspect_revision(args.repo, proof['report'], args.pr, args.destination,
                                      receipt_id=proof['id'])
            print(wire(result).decode('utf-8'))
        else:
            print(revise(args.repo, proof['report'], args.pr, args.destination, receipt_id=proof['id']))
    else:
        require(args.timeout>0 and args.out.is_dir(),'invalid timeout or missing output directory')
        if args.op=='run':
            if process(args,args.input)['report']['excluded']:
                raise SystemExit(10)
            return
        if watch(args):
            raise SystemExit(10)


if __name__=='__main__':
    main()
