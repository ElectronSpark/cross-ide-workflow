"""Continue an existing isolated replay startup without replaying either report."""
from copy import deepcopy
import os
from pathlib import Path
import stat
from tempfile import gettempdir

from batch_git import digest64, exclusive, read_json, read_regular, require, sha
from repair_handoff import _same
from repair_replay import _local, bindings
from repair_replay_receipt import (
    COMPLETE, LOCK, RESERVED, RESERVATION, canonical, checked_record, directory_identity, entries,
    intent_path, locations, lock_identity, persist, recover,
)
from repair_replay_relay import SOURCE, _pilot, _pilot_root, _positive, _uuid4, _relay, run_reserved
from repair_replay_start import arm_replay


def follow_replay(repo, failed, revised, *, issue, query, status, pilot_root, start,
                  directory, engine, engine_sha256, allow_worker=False, send_result=None):
    """Look up original evidence and only perform explicitly enabled new work."""
    require(callable(query) and callable(status) and (send_result is None or callable(send_result)),
            'Pilot status and query callbacks and optional result sender required')
    failed, revised = deepcopy(failed), deepcopy(revised)
    repo = _local(repo, stat.S_ISDIR)
    start = _local(start, stat.S_ISDIR)
    directory = _local(directory, stat.S_ISDIR)
    require(directory.name == 'receipt' and directory.parent.name
            and start == directory.parent.with_name(directory.parent.name + '-start') / 'receipt',
            'replay must use the unique directory paired with its startup')
    outbox = _local(directory.with_name(directory.name + '.relay'), stat.S_ISDIR)
    pilot_root = _local(pilot_root, stat.S_ISDIR)
    temporary = Path(gettempdir()).resolve(strict=True)
    workspaces = (start.parent, directory.parent, pilot_root, repo)
    for index, path in enumerate(workspaces):
        require(path != temporary and path.is_relative_to(temporary)
                and all(not path.is_relative_to(other) and not other.is_relative_to(path)
                        for other in workspaces[:index]),
                'startup, replay, Pilot and source must be separate isolated temporary locations')
    start_location, work_location, out_location = (locations(repo, path)
                                                    for path in (start, directory, outbox))

    paths = (*workspaces, start, directory, outbox, repo / '.git')

    def read_identities():
        return tuple(directory_identity(_local(path, stat.S_ISDIR)) for path in paths)

    identities = read_identities()
    pilot = directory_identity(pilot_root)

    def fixed():
        require(read_identities() == identities, 'replay continuation locations changed')

    fields, _ = bindings(failed, revised, issue)
    parent_id = directory_identity(start.parent)
    start_binding = dict(fields=fields, parent=parent_id, pilot=pilot, location=start_location)
    start_intent = start.parent / f'replay-start-{sha(canonical(fields))}.intent'
    start_lock = start / LOCK
    follow_intent = start.parent / 'replay-follow.intent'
    start_body = dict(op='report_replay', **fields, observation=dict(kind='unresolved'))

    require(entries(start) == RESERVED, 'original replay startup evidence is missing or incomplete')
    startup_lock_id = lock_identity(start_lock)

    def startup_digest():
        fixed()
        with exclusive(start_lock, existing=True):
            require(entries(start) == RESERVED and lock_identity(start_lock) == startup_lock_id,
                    'original replay startup directory or lock changed')
            try:
                record = checked_record(start / RESERVATION, 'start', start_binding,
                                        {'version', 'kind', 'binding', 'original'})
                marker = checked_record(start_intent, 'start_intent', start_binding,
                                        {'version', 'kind', 'binding', 'request_sha256'})
            except FileNotFoundError:
                raise ValueError('original replay startup evidence is missing') from None
            original = record['original']
            require(type(original) is dict and original.keys() == {'area', 'request', 'expected', 'body'}
                    and _same(original['area'], 'integration') and _uuid4(original['request'])
                    and _positive(original['expected']) and _same(original['body'], start_body),
                    'invalid original replay startup envelope')
            digest = sha(canonical(original))
            require(_same(marker['request_sha256'], digest), 'original replay startup intent changed')
            require(entries(start) == RESERVED and lock_identity(start_lock) == startup_lock_id,
                    'original replay startup directory or lock changed')
            fixed()
            return digest, original['expected']

    request_digest, start_version = startup_digest()
    binding = dict(start=start_binding, request_sha256=request_digest, start_lock=list(startup_lock_id),
                   worker_parent=directory_identity(directory.parent),
                   worker=work_location, outbox=out_location)
    bound = os.path.lexists(follow_intent)

    def original_start():
        require(startup_digest() == (request_digest, start_version), 'original replay startup envelope changed')

    def check_binding():
        fixed()
        if not bound:
            require(not os.path.lexists(follow_intent), 'replay continuation binding appeared')
            return
        try:
            checked_record(follow_intent, 'follow_intent', binding, {'version', 'kind', 'binding'})
        except FileNotFoundError:
            raise ValueError('original replay continuation binding is missing') from None

    def live_status():
        fixed()
        current = status()
        require(_pilot_root(current, pilot_root) == pilot, 'replay continuation Pilot changed')
        fixed()
        return current

    def lookup(frame):
        fixed()
        try:
            return query(frame)
        finally:
            fixed()

    def transmit(original):
        original_start()
        check_binding()
        try:
            return send_result(original)
        finally:
            original_start()
            check_binding()

    def disposition(prefix, state):
        require(type(state) is str and state in ('confirmed', 'pending', 'rejected'),
                'invalid replay continuation disposition')
        return prefix + state

    def worker_version():
        record = read_json(read_regular(directory / RESERVATION, limit=8192))
        saved = record.get('binding') if type(record) is dict else None
        require(type(saved) is dict and _same(saved.get('pilot_root_sha256'), pilot)
                and _positive(saved.get('pilot_version')) and saved['pilot_version'] > start_version,
                'original independent replay does not bind the selected Pilot')
        return saved['pilot_version']

    def guarded_status():
        current = live_status()
        original_start()
        check_binding()
        return current

    def guarded_query(frame):
        response = lookup(frame)
        original_start()
        check_binding()
        return response

    def report(sender, recorded=None, checked=None, verified=None):
        require(bound, 'original replay continuation binding is missing')
        original_start()
        check_binding()
        state = _relay(repo, failed, revised, issue=issue, query=guarded_query, status=guarded_status,
                      pilot_root=pilot_root, engine=engine, engine_sha256=engine_sha256,
                      directory=directory, outbox=outbox, send=sender,
                      worker_version=recorded, checked_version=checked, verified=verified)
        original_start()
        check_binding()
        return disposition('result_', state)

    live_status()
    check_binding()
    result_entries = entries(outbox)
    if result_entries:
        require(result_entries == RESERVED, 'original replay result outbox is incomplete')
        return report(None, worker_version())

    require(not os.path.lexists(outbox.with_name(outbox.name + '.intent')),
            'original replay result outbox is missing')
    worker_intent = intent_path(directory, fields)
    require(bound or (not entries(directory) and not os.path.lexists(worker_intent)),
            'original replay continuation binding is missing')
    original_start()
    startup = arm_replay(repo, failed, revised, issue=issue, query=lookup, status=live_status,
                         pilot_root=pilot_root, directory=start, send=None)
    original_start()
    check_binding()
    if startup != 'confirmed':
        require(not bound, 'confirmed replay startup is no longer available')
        return disposition('start_', startup)

    options = dict(issue=issue, query=lookup, engine=engine, engine_sha256=engine_sha256, directory=directory)
    recorded = checked = None
    local_entries = entries(directory)
    if not local_entries:
        available = {directory.name, outbox.name}
        if bound:
            require(entries(directory.parent) <= available | {worker_intent.name},
                    'dedicated replay directory is occupied')
            return 'worker_pending'
        require(entries(directory.parent) == available and not entries(outbox)
                and not os.path.lexists(worker_intent), 'dedicated replay directory is occupied')
        if allow_worker is not True:
            return 'worker_required'
        original_start()
        check_binding()
        persist(follow_intent, 'follow_intent', binding)
        bound = True
        original_start()
        check_binding()
        fresh = dict(options, query=guarded_query)
        result = run_reserved(repo, failed, revised, pilot_root=pilot_root, status=guarded_status, **fresh)
        source = 'fresh'
    else:
        require(bound, 'original replay continuation binding is missing')
        require(local_entries in (RESERVED, COMPLETE), 'original independent replay evidence is incomplete')
        recorded = worker_version()
        unresolved = dict(**fields, observed_sha256=None, state='unresolved', source=SOURCE)
        def check_pilot():
            version, _, identity = _pilot(live_status, pilot_root, fields, unresolved, unresolved)
            require(identity == pilot and version >= recorded,
                    'Pilot no longer matches the recorded replay version')

            return version

        checked = check_pilot()
        result = recover(repo, failed, revised, pilot_identity=pilot,
                         pilot_version=recorded, **options)
        require(check_pilot() == checked, 'Pilot changed during historical replay verification')
        source = 'history'

    original_start()
    check_binding()
    require(type(result) is dict and _same(result.get('source'), source)
            and all(_same(result.get(key), value) for key, value in fields.items()),
            'independent replay evidence differs from the original reports')
    if result.get('state') == 'unresolved':
        require(source == 'history' and result.keys() == {*fields, 'state', 'source'},
                'invalid pending replay evidence')
        return 'worker_pending'
    digest = result.get('observed_sha256')
    require(result.keys() == {*fields, 'state', 'source', 'observed_sha256'} and digest64(digest)
            and _same(result.get('state'), 'matched' if digest == fields['next_sha256'] else 'different'),
            'invalid completed replay evidence')
    if send_result is None:
        return 'result_ready'
    return report(transmit, recorded, checked, dict(result, source='history'))
