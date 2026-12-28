"""Keep one durable local independent replay receipt without automatically rerunning it."""
from copy import deepcopy
import json
import os
from pathlib import Path
import stat

from batch_git import atomic_json, digest64, exclusive, git, physical, read_json, read_regular, require, sha
from repair_handoff import _same
from repair_replay import _local, bindings, run_worker, validate_engine, validate_source


LOCK = 'replay.lock'
RESERVATION = 'reservation.json'
OUTCOME = 'outcome.json'
RESERVED = {LOCK, RESERVATION}
COMPLETE = RESERVED | {OUTCOME}


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=True).encode('ascii')


def directory_identity(path):
    info = physical(path, stat.S_ISDIR)
    require(info.st_ino != 0, 'local directory identity unavailable')
    return sha(canonical([str(path), info.st_dev, info.st_ino]))


def locations(repo, directory):
    _local(repo, stat.S_ISDIR)
    _local(directory, stat.S_ISDIR)
    common = repo / '.git'
    require(physical(common, stat.S_ISDIR) is not None, 'private local repository required')
    registered = git(repo, 'worktree', 'list', '--porcelain', '-z', binary=True, isolated=True)
    trees = [Path(os.fsdecode(row[9:])).resolve(strict=True)
             for row in registered.split(b'\0') if row.startswith(b'worktree ')]
    require(trees and not any(directory.is_relative_to(tree) for tree in [repo, *trees]),
            'receipt directory overlaps a registered worktree')
    for parent in (directory, *directory.parents):
        require(not os.path.lexists(parent / '.git')
                and not all(os.path.lexists(parent / name) for name in ('HEAD', 'objects', 'refs')),
                'receipt directory overlaps a Git repository')
    return dict(repository=directory_identity(repo), git=directory_identity(common),
                directory=directory_identity(directory))


def entries(directory):
    return {entry.name for entry in directory.iterdir()}


def checked_record(path, kind, binding, fields):
    metadata = physical(path, stat.S_ISREG)
    require(metadata.st_nlink == 1, 'linked replay receipt evidence')
    actual = read_json(read_regular(path, limit=8192))
    require(type(actual) is dict and actual.keys() == {*fields, 'digest'},
            'invalid replay receipt fields')
    digest = actual.pop('digest')
    require(digest64(digest) and digest == sha(canonical(actual)), 'invalid replay receipt digest')
    require(type(actual['version']) is int and actual['version'] == 1 and actual['kind'] == kind
            and _same(actual['binding'], binding), 'replay receipt context changed')
    return actual


def persist(path, kind, binding, **values):
    record = dict(version=1, kind=kind, binding=binding, **values)
    atomic_json(path, dict(**record, digest=sha(canonical(record))), replace=False)
    if os.name != 'nt':
        fd = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def lock_identity(path):
    info = physical(path, stat.S_ISREG)
    require(info.st_size == 0 and info.st_nlink == 1 and info.st_ino != 0, 'invalid replay lock')
    return info.st_dev, info.st_ino


def checked_receipts(directory, expected_entries, locked, binding):
    require(entries(directory) == expected_entries and lock_identity(directory / LOCK) == locked,
            'replay receipt directory or lock changed')
    checked_record(directory / RESERVATION, 'reservation', binding, {'version', 'kind', 'binding'})
    if OUTCOME in expected_entries:
        outcome = checked_record(directory / OUTCOME, 'outcome', binding,
                                 {'version', 'kind', 'binding', 'observed_sha256'})
        observed = outcome['observed_sha256']
        require(digest64(observed), 'invalid independent replay digest')
        return observed
    return None


def resume(repo, failed, revised, *, issue, query, engine, engine_sha256, directory):
    """Run one new observation or recheck its original local receipt without replay."""
    return _receipt(repo, failed, revised, issue=issue, query=query, engine=engine,
                    engine_sha256=engine_sha256, directory=directory, history_only=False)


def recover(repo, failed, revised, *, issue, query, engine, engine_sha256, directory):
    """Inspect an existing reservation or outcome without creating evidence or replaying."""
    return _receipt(repo, failed, revised, issue=issue, query=query, engine=engine,
                    engine_sha256=engine_sha256, directory=directory, history_only=True)


def _receipt(repo, failed, revised, *, issue, query, engine, engine_sha256, directory, history_only):
    require(callable(query), 'verification query required')
    failed, revised = deepcopy(failed), deepcopy(revised)
    fields, expected = bindings(failed, revised, issue)
    engine = validate_engine(engine, engine_sha256)
    identity = locations(repo, directory)
    suite = revised['report']['suite']
    spec = revised['report']['batch']
    binding = dict(fields=fields, suite=suite, engine_sha256=engine_sha256, **identity)
    original_entries = entries(directory)
    allowed = (RESERVED, COMPLETE) if history_only else (set(), COMPLETE)
    require(original_entries in allowed, 'replay receipt is incomplete or has unknown files')
    lock_path = directory / LOCK
    initial_lock = lock_identity(lock_path) if original_entries else None

    def read():
        envelope = dict(area='integration_query', body=dict(op='verification_packet', **fields))
        actual = query(envelope)
        require(_same(actual, expected), 'verification packet changed')

    read()
    validate_source(repo, expected)
    fresh = False
    if not original_entries:
        require(locations(repo, directory) == identity and not entries(directory),
                'replay directory changed before creating its lock')
        try:
            with lock_path.open('xb'):
                fresh = True
        except FileExistsError:
            pass
    locked = lock_identity(lock_path)
    require(initial_lock is None or locked == initial_lock, 'replay lock changed')
    lock = exclusive(lock_path, existing=True) if history_only else exclusive(lock_path)
    with lock:
        require(locations(repo, directory) == identity, 'replay directory identity changed')
        require(lock_identity(lock_path) == locked, 'replay lock changed')
        state = entries(directory)
        final_entries = original_entries if history_only else COMPLETE
        if fresh and state == {LOCK}:
            persist(directory / RESERVATION, 'reservation', binding)
            checked_receipts(directory, RESERVED, locked, binding)
            observed = run_worker(repo, spec, suite, engine, engine_sha256)
            require(digest64(observed), 'invalid independent replay digest')
            require(locations(repo, directory) == identity, 'replay directory identity changed')
            checked_receipts(directory, RESERVED, locked, binding)
            persist(directory / OUTCOME, 'outcome', binding, observed_sha256=observed)
            require(checked_receipts(directory, COMPLETE, locked, binding) == observed,
                    'replay result changed after saving')
            source = 'fresh'
        else:
            observed = checked_receipts(directory, final_entries, locked, binding)
            source = 'history'

        read()
        require(locations(repo, directory) == identity, 'replay directory identity changed')
        validate_source(repo, expected)
        validate_engine(engine, engine_sha256)
        require(checked_receipts(directory, final_entries, locked, binding) == observed,
                'replay result changed during final query')
        if observed is None:
            return dict(**fields, source='history', state='unresolved')
        return dict(**fields, observed_sha256=observed,
                    state='matched' if observed == fields['next_sha256'] else 'different',
                    source=source)
