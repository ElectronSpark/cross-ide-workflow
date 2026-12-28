"""Keep one durable local independent replay receipt without automatically rerunning it."""
from copy import deepcopy
import json
import os
from pathlib import Path
import stat
from tempfile import gettempdir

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


def recover(repo, failed, revised, *, issue, query, engine, engine_sha256, directory, pilot_identity=None, pilot_version=None):
    """Inspect an existing reservation or outcome without creating evidence or replaying."""
    return _receipt(repo, failed, revised, issue=issue, query=query, engine=engine,
                    engine_sha256=engine_sha256, directory=directory, history_only=True,
                    pilot_identity=pilot_identity, pilot_version=pilot_version)


def intent_path(directory, fields):
    return directory.parent / f'replay-{sha(canonical(fields))}.intent'


def _intent_context(repo, directory, identity):
    parent = _local(directory.parent, stat.S_ISDIR)
    temporary = Path(gettempdir()).resolve(strict=True)
    require(parent != temporary and parent.is_relative_to(temporary),
            'replay requires a dedicated isolated temporary parent')
    require(locations(repo, directory) == identity, 'replay receipt directory identity changed')
    return directory_identity(parent)


def _fresh_parent(directory):
    relay = directory.with_name(directory.name + '.relay')
    names = entries(directory.parent)
    require(names in ({directory.name}, {directory.name, relay.name}) and not entries(directory),
            'new replay requires a dedicated empty receipt directory')
    if relay.name in names:
        _local(relay, stat.S_ISDIR)
        require(not entries(relay), 'new replay requires an empty relay directory')


def _receipt(repo, failed, revised, *, issue, query, engine, engine_sha256, directory, history_only,
             fresh_guard=None, pilot_identity=None, pilot_version=None):
    require((pilot_identity is None and pilot_version is None)
            or (digest64(pilot_identity) and type(pilot_version) is int and 0 < pilot_version < 2**64),
            'invalid replay Pilot identity or version')
    require(callable(query), 'verification query required')
    failed, revised = deepcopy(failed), deepcopy(revised)
    fields, expected = bindings(failed, revised, issue)
    engine = validate_engine(engine, engine_sha256)
    identity = locations(repo, directory)
    suite = revised['report']['suite']
    spec = revised['report']['batch']
    binding = dict(fields=fields, suite=suite, engine_sha256=engine_sha256, **identity)
    original_entries = entries(directory)
    if fresh_guard is not None:
        require(not history_only and not original_entries, 'reserved replay must start with no local receipt')
    allowed = (RESERVED, COMPLETE) if history_only else (set(), COMPLETE)
    require(original_entries in allowed, 'replay receipt is incomplete or has unknown files')
    lock_path = directory / LOCK
    initial_lock = lock_identity(lock_path) if original_entries else None
    intent = intent_path(directory, fields)
    if original_entries:
        reservation = read_json(read_regular(directory / RESERVATION, limit=8192))
        stored_binding = reservation.get('binding') if type(reservation) is dict else None
        require(type(stored_binding) is dict, 'invalid replay reservation binding')
        guarded = 'parent' in stored_binding
        if 'pilot_root_sha256' in stored_binding or 'pilot_version' in stored_binding:
            recorded_pilot = stored_binding.get('pilot_root_sha256')
            recorded_version = stored_binding.get('pilot_version')
            require(guarded and digest64(recorded_pilot)
                    and type(recorded_version) is int and 0 < recorded_version < 2**64,
                    'invalid recorded replay Pilot identity or version')
            require(pilot_identity is None or recorded_pilot == pilot_identity,
                    'original replay belongs to a different Pilot')
            require(pilot_version is None or recorded_version == pilot_version,
                    'original replay belongs to a different collaboration version')
            binding.update(pilot_root_sha256=recorded_pilot, pilot_version=recorded_version)
    else:
        guarded = True
        if fresh_guard is not None:
            require(pilot_identity is not None, 'reserved replay requires a Pilot identity')
            binding.update(pilot_root_sha256=pilot_identity, pilot_version=pilot_version)
    if guarded:
        binding['parent'] = _intent_context(repo, directory, identity)

    intent_identity = None

    def check_intent():
        nonlocal intent_identity
        if guarded:
            require(_intent_context(repo, directory, identity) == binding['parent'],
                    'replay intent parent identity changed')
            try:
                info = physical(intent, stat.S_ISREG)
                observed_identity = (info.st_dev, info.st_ino)
                require(info.st_ino != 0 and (intent_identity is None or intent_identity == observed_identity),
                        'replay intent file identity changed')
                checked_record(intent, 'replay_intent', binding, {'version', 'kind', 'binding'})
                after = physical(intent, stat.S_ISREG)
                require((after.st_dev, after.st_ino) == observed_identity, 'replay intent file identity changed')
                intent_identity = observed_identity
            except FileNotFoundError:
                raise ValueError('original replay intent is missing') from None
        else:
            require(not os.path.lexists(intent), 'legacy replay conflicts with a guarded intent')

    def check_records(expected_entries, locked):
        check_intent()
        return checked_receipts(directory, expected_entries, locked, binding)

    if original_entries:
        original_observed = check_records(original_entries, initial_lock)
    else:
        require(not os.path.lexists(intent), 'original replay intent already exists')
        _fresh_parent(directory)

    def read():
        envelope = dict(area='integration_query', body=dict(op='verification_packet', **fields))
        actual = query(envelope)
        require(_same(actual, expected), 'verification packet changed')

    read()
    validate_source(repo, expected)
    fresh = not original_entries
    if fresh:
        if fresh_guard is not None:
            fresh_guard()
        require(_intent_context(repo, directory, identity) == binding['parent']
                and not entries(directory) and not os.path.lexists(intent),
                'replay directory or intent changed before reservation')
        _fresh_parent(directory)
        try:
            persist(intent, 'replay_intent', binding)
            check_intent()
            require(not entries(directory), 'replay directory changed before creating its lock')
            with lock_path.open('xb'):
                pass
        except FileExistsError:
            raise ValueError('original replay reservation already exists') from None
    locked = lock_identity(lock_path)
    require(initial_lock is None or locked == initial_lock, 'replay lock changed')
    lock = exclusive(lock_path, existing=True)
    with lock:
        require(locations(repo, directory) == identity, 'replay directory identity changed')
        require(lock_identity(lock_path) == locked, 'replay lock changed')
        state = entries(directory)
        final_entries = original_entries if history_only else COMPLETE
        if fresh:
            require(state == {LOCK}, 'unexpected files in new replay receipt')
            check_intent()
            persist(directory / RESERVATION, 'reservation', binding)
            if fresh_guard is not None:
                fresh_guard()
                validate_source(repo, expected)
                validate_engine(engine, engine_sha256)
            check_records(RESERVED, locked)
            observed = run_worker(repo, spec, suite, engine, engine_sha256)
            require(digest64(observed), 'invalid independent replay digest')
            require(locations(repo, directory) == identity, 'replay directory identity changed')
            check_records(RESERVED, locked)
            persist(directory / OUTCOME, 'outcome', binding, observed_sha256=observed)
            require(check_records(COMPLETE, locked) == observed,
                    'replay result changed after saving')
            source = 'fresh'
        else:
            observed = check_records(final_entries, locked)
            require(observed == original_observed, 'replay result changed during initial query')
            source = 'history'

        read()
        if fresh_guard is not None:
            fresh_guard()
        require(locations(repo, directory) == identity, 'replay directory identity changed')
        validate_source(repo, expected)
        validate_engine(engine, engine_sha256)
        require(check_records(final_entries, locked) == observed,
                'replay result changed during final query')
        if observed is None:
            return dict(**fields, source='history', state='unresolved')
        return dict(**fields, observed_sha256=observed,
                    state='matched' if observed == fields['next_sha256'] else 'different',
                    source=source)
