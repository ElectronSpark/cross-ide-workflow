"""Read a Workflow35 snapshot without opening SQLite or starting a host."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import stat
import sys
from uuid import UUID


class InvalidSnapshot(ValueError):
    """Only constant, non-sensitive descriptions are suitable for CLI output."""


def require(valid, reason):
    if not valid:
        raise InvalidSnapshot(reason)


def read(root, *parts):
    path = root
    for part in (*parts, None):
        info = path.lstat()
        require(not getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                'reparse point')
        if part is None:
            require(stat.S_ISREG(info.st_mode), 'not a regular file')
            return path.read_bytes()
        require(stat.S_ISDIR(info.st_mode), 'not a directory')
        path = path / part


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), 'duplicate JSON key')
    return obj


def decode(value):
    return json.loads(value if isinstance(value, str) else value.decode('utf-8'),
                      object_pairs_hook=unique)


def number(n):
    return type(n) is int and 0 <= n < 2**64


def binary(values):
    require(type(values) is list and all(type(x) is int for x in values), 'invalid bytes')
    return bytes(values)


def check_head(head, lineage, revision, digest):
    require(set(head) == {'lineage', 'revision', 'digest'} and number(head['revision'])
            and head['revision'] == revision and binary(head['lineage']) == lineage
            and binary(head['digest']) == digest, 'head mismatch')


def check_jobs(office, accepted, previous_count):
    # Compare stable receipt fields only. Later hosts can add default fields to old jobs.
    jobs = office['items']
    require(type(jobs) is list and len(jobs) >= previous_count, 'missing historical job')
    for index, item in enumerate(jobs, 1):
        require(number(item['id']) and item['id'] == index and number(item['attempt'])
                and number(item['run']), 'job identity')
        if index in accepted or item['state'] == 'done':
            stamp = tuple(item[k] for k in ('state', 'group', 'attempt', 'run', 'candidate', 'review'))
            stamp += tuple(item.get(k) for k in ('binding', 'author', 'reviewer'))
            require(accepted.setdefault(index, stamp) == stamp, 'changed signed job')
    require(all(i <= len(jobs) for i in accepted), 'missing signed job')


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode()


def verify(root, revision, receipt=None, offline_tip=False, *, prefix_revisions=()):
    require(number(revision) and revision > 0, 'invalid revision')
    name = f'snapshot-{revision}'
    raw_head = read(root, 'backups', name, 'head')
    raw_records = read(root, 'backups', name, 'records')
    records_hash = sha256(raw_records).digest()
    fingerprint = sha256(sha256(raw_head).digest() + records_hash).hexdigest()
    requested = set(prefix_revisions)
    require(all(number(n) and 0 < n <= revision for n in requested), 'invalid prefix revision')
    records_end = b'\n' if raw_records.endswith(b'\n') else b''
    head_end = b'\n' if raw_head.endswith(b'\n') else b''
    if receipt is not None:
        require(str(UUID(receipt)) == receipt.lower(), 'invalid receipt identifier')
        require(read(root, 'backups', 'receipt-' + receipt) == f'{name} {fingerprint}'.encode(),
                'receipt mismatch')
    segment = decode(raw_records)
    del raw_records
    require(set(segment) == {'base', 'entries', 'tip'} and type(segment['entries']) is list
            and len(segment['entries']) == revision, 'segment length or format')
    lineage = binary(segment['base']['lineage'])
    require(len(lineage) == 16, 'invalid lineage')
    digest = sha256(b'workflow-s2/v1' + lineage + b'workflow-35').digest()
    check_head(segment['base'], lineage, 0, digest)
    if requested:
        # The host exports compact JSON. Hash each entry just once, cloning the
        # running hash at a requested watermark to append only its own tip.
        prefixes = {}
        running = sha256(b'{"base":' + compact(segment['base']) + b',"entries":[')
    config_digest = sha256(read(root, 'config.json')).digest()
    bound = False
    confirmed = False
    office = None
    accepted = {}
    for expected, entry in enumerate(segment['entries'], 1):
        require(type(entry) is list and len(entry) == 2, 'invalid entry')
        n, payload = entry
        require(number(n) and n == expected and type(payload) is str, 'journal gap')
        step = sha256(digest + n.to_bytes(8, 'big'))
        step.update(payload.encode('utf-8'))
        digest = step.digest()
        if requested:
            if n > 1:
                running.update(b',')
            running.update(compact(entry))
            if n in requested or n == revision:
                tip = compact({**segment['tip'], 'revision': n, 'digest': list(digest)})
                full = running.copy()
                full.update(b'],"tip":' + tip + b'}' + records_end)
                if n == revision:
                    require(full.digest() == records_hash and tip + head_end == raw_head,
                            'unrecognized snapshot encoding')
                if n in requested:
                    prefixes[str(n)] = {'head': sha256(tip + head_end).hexdigest(),
                                        'records': full.hexdigest()}
        changes = decode(payload)
        require(type(changes) is list and changes, 'empty transaction')
        for change in changes:
            require(type(change) is list and len(change) == 3, 'invalid change')
            bucket, key, value = change
            require(type(bucket) is str and type(key) is str, 'invalid key')
            data = binary(value)
            if (bucket, key) == ('office', 'binding'):
                require(data == config_digest, 'configuration binding')
                bound = True
            elif (bucket, key) == ('office', 'v1'):
                previous_count = len(office['items']) if office is not None else 0
                office = decode(data)
                check_jobs(office, accepted, previous_count)
            elif receipt and (bucket, key) == ('web_requests', receipt):
                request = decode(data)
                require(request['op'] == 'backup' and request['request'] == receipt
                        and n == revision, 'wrong backup request')
                confirmed = True
    check_head(segment['tip'], lineage, revision, digest)
    check_head(decode(raw_head), lineage, revision, digest)
    require(bound and office is not None, 'missing office or binding')
    require(receipt is None or confirmed, 'missing backup request')
    if offline_tip:
        identity = decode(read(root, 'ledger', 'identity'))
        active = decode(read(root, 'ledger', 'active'))
        require(identity['project'] == 'workflow-35' and binary(identity['lineage']) == lineage,
                'ledger identity')
        require(active['pending'] is None, 'pending ledger transaction')
        check_head(active['head'], lineage, revision, digest)
    require(number(office['revision']) and type(office['paused']) is bool, 'invalid office')
    states = {'queued', 'running', 'reviewing', 'uncertain', 'blocked', 'returned', 'acceptance', 'done'}
    require(all(item['state'] in states for item in office['items']), 'unknown job state')
    jobs = json.dumps(office['items'], sort_keys=True, separators=(',', ':'), ensure_ascii=False)
    result = {
        'ok': True, 'revision': revision, 'snapshot_sha256': fingerprint,
        'receipt_checked': confirmed, 'offline_tip_checked': offline_tip,
        'office_revision': office['revision'], 'paused': office['paused'],
        'pending': office.get('native', {}).get('pending') is not None,
        'items_sha256': sha256(jobs.encode('utf-8')).hexdigest(),
        'items': [{k: item[k] for k in ('id', 'attempt', 'run', 'state')} for item in office['items']],
    }
    if requested:
        result['prefixes'] = prefixes
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('runtime', type=Path)
    parser.add_argument('revision')
    parser.add_argument('--receipt', metavar='UUID')
    parser.add_argument('--offline-tip', action='store_true',
                        help='compare ledger identity and active head only after a clean stop')
    parser.add_argument('--copy-root', type=Path, help='compare a cold copy of the runtime')
    args = parser.parse_args()
    try:
        request = (int(args.revision), args.receipt, args.offline_tip)
        result = verify(args.runtime, *request)
        if args.copy_root:
            require(verify(args.copy_root, *request) == result, 'copy mismatch')
        result['copy_checked'] = args.copy_root is not None
    except (InvalidSnapshot, OSError, ValueError, LookupError, TypeError, AttributeError,
            OverflowError, RecursionError) as exc:
        reason = str(exc) if isinstance(exc, InvalidSnapshot) else 'unreadable or invalid input'
        print(json.dumps({'ok': False, 'reason': reason}), file=sys.stderr)
        return 1
    print(json.dumps(result))
    return 0


if __name__ == '__main__':
    sys.exit(main())
