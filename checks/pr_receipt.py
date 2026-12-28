"""Confirm one synthetic PR delivery on a caller-connected, isolated Pilot.

Use a dedicated empty directory under the system temp directory and a stable,
non-secret instance identifier. The caller owns the connection and endpoint.
"""
from contextlib import contextmanager
from hashlib import sha256
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import stat
import tempfile


class ReceiptConflict(ValueError):
    """The checkpoint and the supplied operation or receipt disagree."""


class ReceiptBusy(ValueError):
    """Another process holds this checkpoint's lock."""


CHECKPOINT = 'pr-receipts.json'
LOCK = 'pr-receipts.lock'
MAX_SIZE = 1024 * 1024
MAX_U64 = 2**64 - 1
STATES = ('pending', 'confirmed', 'rejected')


def require(condition, message):
    if not condition:
        raise ValueError(message)


def shape(value, fields):
    return type(value) is dict and value.keys() == fields


def positive(value):
    return type(value) is int and 1 <= value <= MAX_U64


def text_is(value, expected):
    return type(value) is str and value == expected


def digest(value, length):
    return (type(value) is str and len(value) == length
            and re.fullmatch('[0-9a-f]+', value) is not None and value != '0' * length)


def request_id(value):
    return type(value) is str and re.fullmatch(
        '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}', value,
        flags=re.IGNORECASE) is not None


def wire(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':')).encode('ascii')


def envelope(original):
    require(shape(original, {'area', 'request', 'expected', 'body'})
            and text_is(original['area'], 'integration') and request_id(original['request'])
            and positive(original['expected']), 'invalid original integration envelope')
    body = original['body']
    require(shape(body, {'op', 'binding', 'event'}) and text_is(body['op'], 'observe_pr')
            and digest(body['binding'], 64), 'invalid original observation')
    event = body['event']
    require(shape(event, {'delivery', 'repo_id', 'target_ref', 'remote_pr',
                          'base', 'head', 'merge', 'merge_parents'})
            and all(positive(event[key]) for key in ('delivery', 'repo_id', 'remote_pr'))
            and text_is(event['target_ref'], 'refs/heads/main'), 'invalid original PR delivery')
    base, head, merge = event['base'], event['head'], event['merge']
    require(any(digest(base, length) and digest(head, length) for length in (40, 64))
            and base != head and type(event['merge_parents']) is list, 'invalid PR commit or parents')
    require((merge is None and event['merge_parents'] == [])
            or (digest(merge, len(base)) and merge not in (base, head)
                and all(type(parent) is str for parent in event['merge_parents'])
                and event['merge_parents'] == [base, head]), 'invalid synthetic merge evidence')
    return wire(original)


def physical(path, kind, *, optional=False):
    try:
        info = path.lstat()
    except FileNotFoundError:
        if optional:
            return False
        raise
    require(kind(info.st_mode) and not (
        getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    ) and (kind is not stat.S_ISREG or info.st_nlink == 1), 'unexpected checkpoint file type')
    return True


def workspace(directory):
    root = Path(directory)
    configured = next((os.environ[key] for key in ('TMPDIR', 'TEMP', 'TMP') if os.environ.get(key)), None)
    if configured is None:
        configured = Path(os.environ.get('LOCALAPPDATA', '')) / 'Temp' if os.name == 'nt' else '/tmp'
    temp = Path(configured)
    require(temp.is_absolute() and not temp.drive.startswith('\\\\')
            and root.is_absolute() and not root.drive.startswith('\\\\') and '..' not in root.parts,
            'use a dedicated absolute temp directory')
    parts = tuple(part.casefold() for part in root.parts)
    require(('workflow35', 'live') not in zip(parts, parts[1:]), 'use an isolated Pilot directory')
    temp = temp.resolve(strict=True)
    require(root != temp and root.is_relative_to(temp), 'use a dedicated absolute temp directory')
    for path in (*reversed(root.parents), root):
        physical(path, stat.S_ISDIR)
    return root


@contextmanager
def exclusive(path, *, existing=False):
    physical(path, stat.S_ISREG, optional=not existing)
    with path.open('r+b' if existing else 'a+b') as lock:
        lock.seek(0)
        try:
            if os.name == 'nt':
                import msvcrt
                msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise ReceiptBusy('another process owns the PR checkpoint') from None
        yield lock


def read_json(path):
    def unique(pairs):
        data = dict(pairs)
        require(len(data) == len(pairs), 'duplicate checkpoint field')
        return data

    physical(path, stat.S_ISREG)
    with path.open('rb') as stream:
        data = stream.read(MAX_SIZE + 1)
    require(len(data) <= MAX_SIZE, 'PR checkpoint exceeds the size limit')
    return json.loads(data, object_pairs_hook=unique)


def reserve_terminal_space(data, pending_count):
    growth = max(map(len, STATES)) - len('pending')
    require(len(wire(data)) + pending_count * growth <= MAX_SIZE,
            'PR checkpoint has insufficient room for terminal receipts')


def atomic_json(path, value):
    data = wire(value)
    require(len(data) <= MAX_SIZE, 'PR checkpoint exceeds the size limit')
    fd, name = tempfile.mkstemp(dir=path.parent, prefix='.pr-receipts-')
    scratch = Path(name)
    try:
        with os.fdopen(fd, 'wb') as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(scratch, path)
        if os.name != 'nt':
            directory = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
    finally:
        scratch.unlink(missing_ok=True)


def load(path, lock, instance_sha256, *, initialize=True):
    lock.seek(0)
    marker = lock.read(2)
    exists = physical(path, stat.S_ISREG, optional=True)
    if initialize and marker == b'' and not exists:
        require(all(item.name == LOCK for item in path.parent.iterdir()), 'use an empty PR checkpoint directory')
        return dict(version=1, instance_sha256=instance_sha256, receipts={})
    require(marker in (b'1', b'2') and exists, 'the original PR checkpoint is missing or incomplete')
    data = read_json(path)
    require(shape(data, {'version', 'instance_sha256', 'receipts'}) and type(data['version']) is int
            and data['version'] == 1 and digest(data['instance_sha256'], 64)
            and type(data['receipts']) is dict and data['receipts'], 'invalid PR checkpoint')
    if data['instance_sha256'] != instance_sha256:
        raise ReceiptConflict('checkpoint belongs to another Pilot instance')
    requests = set()
    for key, row in data['receipts'].items():
        parts = key.split('/')
        require(len(parts) == 2 and all(re.fullmatch('[1-9][0-9]{0,19}', part) is not None
                                        and positive(int(part)) for part in parts)
                and shape(row, {'request', 'envelope_sha256', 'state'})
                and request_id(row['request']) and row['request'].lower() not in requests
                and digest(row['envelope_sha256'], 64) and row['state'] in STATES,
                'invalid stored PR receipt')
        requests.add(row['request'].lower())
    return data


def _check_lock(path, lock):
    lock_path = path.parent / LOCK
    try:
        physical(lock_path, stat.S_ISREG)
        current = lock_path.lstat()
    except FileNotFoundError:
        raise ReceiptConflict('original PR checkpoint lock disappeared') from None
    held = os.fstat(lock.fileno())
    if not held.st_ino or (current.st_dev, current.st_ino) != (held.st_dev, held.st_ino):
        raise ReceiptConflict('original PR checkpoint lock changed')


def _intent_path(root, fingerprint):
    return root.parent / f'.pr-{fingerprint}.intent'


def _directory_binding(root):
    workspace(root.parent)
    workspace(root)
    for path in (root, *root.parents):
        require(not os.path.lexists(path / '.git')
                and not all(os.path.lexists(path / entry) for entry in ('HEAD', 'objects', 'refs')),
                'PR checkpoint must be outside Git directories')
    directory = root.stat()
    parent = root.parent.stat()
    require(directory.st_ino != 0 and parent.st_ino != 0, 'PR directory identity unavailable')
    return (parent.st_dev, parent.st_ino), (directory.st_dev, directory.st_ino)


def _intent_bytes(path, lock, fingerprint, directories, marker):
    held = os.fstat(lock.fileno())
    require(held.st_ino != 0, 'PR lock identity unavailable')
    binding = dict(version=1, marker=marker.decode('ascii'), instance_sha256=fingerprint,
                   directory=path.parent.name, physical=directories, lock=(held.st_dev, held.st_ino))
    return sha256(wire(binding)).hexdigest().encode('ascii')


def _guard(path, lock, fingerprint, marker):
    intent = _intent_path(path.parent, fingerprint)
    directories = _directory_binding(path.parent)
    if not physical(intent, stat.S_ISREG, optional=True):
        raise ReceiptConflict('original PR checkpoint intent is missing')
    before = intent.lstat()
    with intent.open('rb') as stream:
        held = os.fstat(stream.fileno())
        recorded = stream.read(65)
    physical(intent, stat.S_ISREG)
    after = intent.lstat()
    if (not held.st_ino or not os.path.samestat(before, held)
            or not os.path.samestat(held, after)):
        raise ReceiptConflict('original PR checkpoint intent file changed')
    _check_lock(path, lock)
    if (_directory_binding(path.parent) != directories
            or recorded != _intent_bytes(path, lock, fingerprint, directories, marker)):
        raise ReceiptConflict('original PR checkpoint intent changed')


def _persist_intent(path, lock, fingerprint, directories, marker):
    intent = _intent_path(path.parent, fingerprint)
    try:
        with intent.open('xb') as stream:
            stream.write(_intent_bytes(path, lock, fingerprint, directories, marker))
            stream.flush()
            os.fsync(stream.fileno())
    except FileExistsError:
        raise ReceiptConflict('original PR checkpoint intent already exists') from None
    if os.name != 'nt':
        fd = os.open(intent.parent, os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def _reserve(path, lock, fingerprint, directories):
    require(_directory_binding(path.parent) == directories, 'PR checkpoint directory changed')
    _check_lock(path, lock)
    lock.seek(0, os.SEEK_END)
    require(lock.tell() == 0 and not os.path.lexists(path),
            'original PR checkpoint appeared before reservation')
    _persist_intent(path, lock, fingerprint, directories, b'2')
    _guard(path, lock, fingerprint, b'2')
    lock.seek(0, os.SEEK_END)
    require(lock.tell() == 0 and not os.path.lexists(path), 'PR checkpoint changed before first write')
    lock.write(b'2')
    lock.flush()
    os.fsync(lock.fileno())
    _guard(path, lock, fingerprint, b'2')


def _read_locked(path, lock, instance_sha256, *, initialize=False, guard_required=False):
    _check_lock(path, lock)
    # Invalidate buffered marker bytes before revalidating the held file.
    lock.seek(0, os.SEEK_END)
    data = load(path, lock, instance_sha256, initialize=initialize)
    lock.seek(0)
    marker = lock.read(2)
    has_intent = os.path.lexists(_intent_path(path.parent, instance_sha256))
    if marker == b'2' or (marker == b'1' and (has_intent or guard_required)):
        _guard(path, lock, instance_sha256, marker)
    elif has_intent:
        raise ReceiptConflict('original PR checkpoint marker changed')
    _check_lock(path, lock)
    return data


def _require_unchanged(read, data):
    if wire(read()) != wire(data):
        raise ReceiptConflict('original PR checkpoint changed during the callback')


def invoke(callback, payload):
    try:
        response = callback(payload)
    except (OSError, HTTPException, json.JSONDecodeError, UnicodeDecodeError):
        return None, None
    if type(response) is tuple and len(response) == 2 and type(response[0]) is int:
        return response
    return None, None


def queried(status, response, request):
    if status == 200 and shape(response, {'ok', 'result'}) and response['ok'] is True:
        result = response['result']
        if (shape(result, {'request', 'found', 'accepted'}) and text_is(result['request'], request)
                and result['found'] is True and type(result['accepted']) is bool):
            return 'confirmed' if result['accepted'] else 'rejected'
    return 'pending'


def sent(status, response, body):
    if (status in (400, 403, 409) and shape(response, {'ok', 'error'})
            and response['ok'] is False and type(response['error']) is str and response['error']):
        return 'rejected'
    if status != 200 or not shape(response, {'ok', 'result'}) or response['ok'] is not True:
        return 'pending'
    result = response['result']
    fields = {'synthetic', 'id', 'binding', 'repo_id', 'target_ref', 'local_pr', 'remote_pr',
              'jobs', 'opened', 'merged', 'unique', 'state', 'deliveries'}
    if type(result) is dict and result.get('unchanged') is True:
        fields.add('unchanged')
    if not shape(result, fields):
        return 'pending'
    event = body['event']
    if (result['synthetic'] is not True or not text_is(result['binding'], body['binding'])
            or not digest(result['id'], 64) or not text_is(result['target_ref'], event['target_ref'])
            or not all(positive(result[key]) and result[key] == event[key] for key in ('repo_id', 'remote_pr'))
            or not positive(result['local_pr']) or type(result['jobs']) is not list
            or not 1 <= len(result['jobs']) <= 16 or not all(positive(job) for job in result['jobs'])
            or len(set(result['jobs'])) != len(result['jobs'])
            or type(result['opened']) is not bool or not positive(result['deliveries'])
            or result['deliveries'] > 128):
        return 'pending'
    opened, merged = result['opened'], result['merged']
    if merged is not None and (not digest(merged, len(event['base'])) or merged in (event['base'], event['head'])):
        return 'pending'
    state = ('merged' if merged is not None else 'opened') if opened else 'awaiting_open'
    if (not text_is(result['state'], state) or not positive(result['unique'])
            or result['unique'] > result['deliveries']
            or result['unique'] != int(opened) + int(merged is not None)
            or (not opened if event['merge'] is None else merged != event['merge'])):
        return 'pending'
    return 'confirmed'


def confirm(directory, instance, original, *, query, send):
    """Return pending, confirmed or rejected without retrying an observation.

    Each callback accepts a JSON object and returns an (HTTP status, JSON object)
    tuple. The caller must keep both callbacks bound to the same Pilot and use
    the same non-secret instance identifier after restart. A recognizable send
    response requires an exact receipt lookup before it becomes terminal.
    """
    require(type(instance) is str and re.fullmatch('[A-Za-z0-9][A-Za-z0-9._-]{0,63}', instance)
            is not None and callable(query) and callable(send), 'invalid Pilot identifier or callbacks')
    encoded = envelope(original)
    original = json.loads(encoded)
    instance_sha256 = sha256(instance.encode('ascii')).hexdigest()
    fingerprint = sha256(encoded).hexdigest()
    root = workspace(directory)
    path = root / CHECKPOINT
    request = original['request']
    event = original['body']['event']
    delivery = f"{event['repo_id']}/{event['delivery']}"

    has_checkpoint = os.path.lexists(path)
    if not has_checkpoint and os.path.lexists(_intent_path(root, instance_sha256)):
        raise ReceiptConflict('original PR checkpoint is missing')
    directories = _directory_binding(root) if not has_checkpoint else None
    with exclusive(root / LOCK, existing=has_checkpoint) as lock:
        data = _read_locked(path, lock, instance_sha256, initialize=True)

        guard_required = os.path.lexists(_intent_path(root, instance_sha256))

        def read():
            return _read_locked(path, lock, instance_sha256, guard_required=guard_required)

        rows = data['receipts']
        row = rows.get(delivery)
        sent_result = None
        if row is None:
            if any(prior['request'].lower() == request.lower() for prior in rows.values()):
                raise ReceiptConflict('request belongs to another PR delivery')
            first = not rows
            row = dict(request=request, envelope_sha256=fingerprint, state='pending')
            rows[delivery] = row
            reserve_terminal_space(data, sum(entry['state'] == 'pending' for entry in rows.values()))
            if first:
                require(directories is not None, 'original PR checkpoint disappeared')
                _reserve(path, lock, instance_sha256, directories)
                guard_required = True
            else:
                lock.seek(0)
                require(lock.read(2) == b'2', 'historical PR checkpoint cannot send new observations')
                _guard(path, lock, instance_sha256, b'2')
            atomic_json(path, data)
            _require_unchanged(read, data)
            status, response = invoke(send, json.loads(encoded))
            _require_unchanged(read, data)
            sent_result = sent(status, response, original['body'])
            if sent_result == 'pending':
                return 'pending'
        else:
            if row['request'] != request or row['envelope_sha256'] != fingerprint:
                raise ReceiptConflict('delivery differs from the original checkpoint')
            if row['state'] == 'pending':
                reserve_terminal_space(data, 1)
            lock.seek(0)
            if lock.read(2) == b'1' and not os.path.lexists(_intent_path(root, instance_sha256)):
                directories = _directory_binding(root)
                _require_unchanged(read, data)
                _persist_intent(path, lock, instance_sha256, directories, b'1')
                guard_required = True
                _require_unchanged(read, data)
        status, response = invoke(query, dict(area='receipt_query', body=json.loads(encoded)))
        _require_unchanged(read, data)
        result = queried(status, response, request)
        if sent_result is not None and result not in ('pending', sent_result):
            raise ReceiptConflict('original receipt contradicts the observation response')
        if result != 'pending' and result != row['state']:
            if row['state'] != 'pending':
                raise ReceiptConflict('original receipt changed terminal outcome')
            row['state'] = result
            atomic_json(path, data)
        return result


@contextmanager
def _checkpoint_reader(directory, instance):
    require(type(instance) is str and re.fullmatch('[A-Za-z0-9][A-Za-z0-9._-]{0,63}', instance)
            is not None, 'invalid Pilot identifier')
    root = workspace(directory)
    path = root / CHECKPOINT
    fingerprint = sha256(instance.encode('ascii')).hexdigest()
    require(physical(root / LOCK, stat.S_ISREG, optional=True), 'no original PR checkpoint')
    with exclusive(root / LOCK, existing=True) as lock:
        guard_required = os.path.lexists(_intent_path(root, fingerprint))

        def read():
            nonlocal guard_required
            data = _read_locked(path, lock, fingerprint, guard_required=guard_required)
            guard_required = guard_required or os.path.lexists(_intent_path(root, fingerprint))
            return data

        yield path, read


@contextmanager
def existing_checkpoint(directory, instance):
    with _checkpoint_reader(directory, instance) as (path, read):
        yield path, read()


def disposition(rows):
    counts = dict.fromkeys(STATES, 0)
    pending = []
    for key, row in rows.items():
        counts[row['state']] += 1
        if row['state'] == 'pending':
            pending.append(tuple(map(int, key.split('/'))))
    return dict(total=len(rows), confirmed=counts['confirmed'], rejected=counts['rejected'],
                pending=counts['pending'],
                pending_ids=[dict(repo_id=repo_id, delivery=delivery)
                             for repo_id, delivery in sorted(pending)])


def summary(directory, instance):
    """Read counts and pending repository/delivery IDs without creating a checkpoint."""
    with existing_checkpoint(directory, instance) as (_, data):
        return disposition(data['receipts'])


def _verify_sweep_original(rows, original, *, expected=None):
    encoded = envelope(original)
    frozen = json.loads(encoded)
    event = frozen['body']['event']
    key = f"{event['repo_id']}/{event['delivery']}"
    row = rows.get(key)
    if (row is None or (expected is not None and key != expected)
            or row['request'] != frozen['request']
            or row['envelope_sha256'] != sha256(encoded).hexdigest()):
        raise ReceiptConflict('sweep originals do not match the checkpoint')
    return key, frozen


def _sweep_locked(path, read, data, verified, query, *, check_progress=None):
    rows = data['receipts']
    reserve_terminal_space(data, sum(rows[key]['state'] == 'pending' for key in verified))
    for key, frozen in verified.items():
        row = rows[key]
        if row['state'] != 'pending':
            continue
        expected_request = row['request']
        lookup = dict(area='receipt_query', body=json.loads(wire(frozen)))
        try:
            status, response = invoke(query, lookup)
        finally:
            _require_unchanged(read, data)
            if check_progress is not None:
                check_progress()
        state = queried(status, response, expected_request)
        if state != 'pending':
            row['state'] = state
            atomic_json(path, data)
    return disposition(rows)


def sweep(directory, instance, originals, *, query):
    """Check each supplied pending original once. Only the caller retains original envelopes."""
    require(type(originals) in (list, tuple) and 1 <= len(originals) <= 32 and callable(query),
            'sweep requires 1 to 32 original envelopes and one query callback')
    with _checkpoint_reader(directory, instance) as (path, read):
        data = read()
        verified = {}
        for original in originals:
            key, frozen = _verify_sweep_original(data['receipts'], original)
            if key in verified:
                raise ReceiptConflict('sweep originals do not match the checkpoint')
            verified[key] = frozen
        return _sweep_locked(path, read, data, verified, query)


def _window_key(pair):
    return f'{pair[0]}/{pair[1]}'


def _window_cursor(data, last, upper):
    rows = data['receipts']
    anchors = [rows.get(_window_key(pair)) for pair in (last, upper)]
    require(all(row is not None for row in anchors), 'PR sweep cursor anchor is missing')
    instance = data['instance_sha256']
    proof = wire([instance, last, upper, [
        [row['request'], row['envelope_sha256']] for row in anchors
    ]])
    return dict(instance_sha256=instance, last=list(last), upper=list(upper),
                anchors_sha256=sha256(proof).hexdigest())


def _window_pair(value):
    require(type(value) is list and len(value) == 2 and all(map(positive, value)),
            'invalid PR sweep cursor key')
    return tuple(value)


def _progress_store(directory, progress_dir, filename):
    original = workspace(directory).resolve(strict=True)
    root = workspace(progress_dir).resolve(strict=True)
    require(not root.is_relative_to(original) and not original.is_relative_to(root),
            'progress must be outside the checkpoint directory')
    path = root / filename

    def ident():
        workspace(root)
        meta = root.lstat()
        require(meta.st_ino != 0, 'progress directory has no physical identity')
        return meta.st_dev, meta.st_ino

    root_id = ident()

    def stamp():
        physical(path, stat.S_ISREG)
        meta = path.lstat()
        require(meta.st_ino != 0, 'progress file has no physical identity')
        return meta.st_dev, meta.st_ino, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns

    def read():
        require(ident() == root_id, 'progress directory changed')
        names = {entry.name for entry in root.iterdir()}
        if not names:
            return None, None
        require(names == {filename}, 'unexpected files in progress directory')
        before = stamp()
        saved = read_json(path)
        require(type(saved) is dict, 'saved progress must be an object')
        require(stamp() == before and ident() == root_id, 'progress file changed while reading')
        return saved, (before, wire(saved))

    return path, read


def sweep_window(directory, instance, *, load_original, query, cursor=None):
    """Query one bounded window of pending originals.

    Keep and resume the returned cursor as trusted caller state. It bounds a
    round, but does not attest to checkpoint retention or prevent rollback.
    The loader receives numeric repository and delivery IDs; None skips a row.
    """
    require(callable(load_original) and callable(query), 'invalid PR sweep callbacks')
    with _checkpoint_reader(directory, instance) as (path, read):
        return _sweep_window(path, read, read(), cursor, load_original, query)


def _sweep_window(path, read, data, cursor, load_original, query, *, check_progress=None):
    rows = data['receipts']
    pending = [(row['repo_id'], row['delivery']) for row in disposition(rows)['pending_ids']]
    if cursor is None:
        last = (0, 0)
        upper = pending[-1] if pending else last
    else:
        require(shape(cursor, {'instance_sha256', 'last', 'upper', 'anchors_sha256'})
                and digest(cursor['anchors_sha256'], 64)
                and text_is(cursor['instance_sha256'], data['instance_sha256']),
                'invalid PR sweep cursor')
        last, upper = _window_pair(cursor['last']), _window_pair(cursor['upper'])
        require(last < upper and cursor == _window_cursor(data, last, upper),
                'PR sweep cursor does not match the checkpoint')
    eligible = [pair for pair in pending if last < pair <= upper]
    selected = eligible[:32]
    next_cursor = _window_cursor(data, selected[-1], upper) if len(eligible) > 32 else None
    verified, missing = {}, []
    for repo_id, delivery in selected:
        try:
            original = load_original(repo_id, delivery)
        finally:
            _require_unchanged(read, data)
            if check_progress is not None:
                check_progress()
        if original is None:
            missing.append(dict(repo_id=repo_id, delivery=delivery))
        else:
            key = _window_key((repo_id, delivery))
            _, verified[key] = _verify_sweep_original(rows, original, expected=key)
    return dict(summary=_sweep_locked(path, read, data, verified, query,
                                       check_progress=check_progress),
                missing=missing, next_cursor=next_cursor)


def _saved_window_cursor(data, saved):
    if saved is None:
        return None
    require(shape(saved, {'instance_sha256', 'next_cursor', 'missing'})
            and text_is(saved['instance_sha256'], data['instance_sha256'])
            and type(saved['missing']) is list and len(saved['missing']) <= 32,
            'invalid saved PR sweep progress')
    missing = []
    for row in saved['missing']:
        require(shape(row, {'repo_id', 'delivery'}), 'invalid saved PR sweep missing row')
        pair = _window_pair([row['repo_id'], row['delivery']])
        require(_window_key(pair) in data['receipts'] and (not missing or missing[-1] < pair),
                'invalid saved PR sweep missing order or identity')
        missing.append(pair)
    cursor = saved['next_cursor']
    if cursor is not None:
        require(type(cursor) is dict and 'last' in cursor, 'invalid saved PR sweep cursor')
        last = _window_pair(cursor['last'])
        require(not missing or missing[-1] <= last, 'saved missing PR lies beyond its window')
    return cursor


def sweep_saved(directory, instance, *, progress_dir, load_original, query):
    """Run and save one query-only window under the original checkpoint lock.

    A crash before the progress save may repeat lookups for still-pending rows.
    Committed outcomes are retained. The lock coordinates cooperating callers;
    it does not prevent rollback or interference by noncooperating writers.
    """
    require(callable(load_original) and callable(query), 'invalid PR sweep callbacks')
    with _checkpoint_reader(directory, instance) as (path, read):
        data = read()
        progress_path, read_progress = _progress_store(directory, progress_dir, 'sweep-progress.json')
        saved, stamp = read_progress()
        cursor = _saved_window_cursor(data, saved)

        def check_progress():
            require(read_progress()[1] == stamp, 'saved PR sweep progress changed')

        result = _sweep_window(path, read, data, cursor, load_original, query,
                               check_progress=check_progress)
        _require_unchanged(read, data)
        check_progress()
        atomic_json(progress_path, dict(instance_sha256=data['instance_sha256'],
                                        next_cursor=result['next_cursor'], missing=result['missing']))
        return result
