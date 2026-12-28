"""Read-only audit of caller-supplied originals against existing PR checkpoints."""
from hashlib import sha256
import json

from pr_receipt import (
    ReceiptConflict, _checkpoint_reader, envelope, existing_checkpoint, invoke, queried, require, wire,
)

PAGE_SIZE = 32


def audit(directory, instance, originals, *, query):
    """Return one bounded, redacted audit result per original, in input order."""
    require(type(originals) in (list, tuple) and 1 <= len(originals) <= 32 and callable(query),
            'audit requires 1 to 32 original envelopes and one query callback')
    with existing_checkpoint(directory, instance) as (_, data):
        return _query(_verify(data, originals), query)


def _verify(data, originals):
    rows = data['receipts']
    verified = {}
    for original in originals:
        encoded = envelope(original)
        frozen = json.loads(encoded)
        event = frozen['body']['event']
        repo_id, delivery = event['repo_id'], event['delivery']
        key = f'{repo_id}/{delivery}'
        row = rows.get(key)
        if (key in verified or row is None or row['request'] != frozen['request']
                or row['envelope_sha256'] != sha256(encoded).hexdigest()):
            raise ReceiptConflict('audit originals do not match the checkpoint')
        verified[key] = repo_id, delivery, row['request'], row['state'], encoded
    return list(verified.values())


def _query(verified, query, *, after_query=None):
    results = []
    for repo_id, delivery, request, saved, encoded in verified:
        status, response = invoke(query, dict(area='receipt_query', body=json.loads(encoded)))
        if after_query is not None:
            after_query()
        observed = queried(status, response, request)
        if observed == 'pending':
            conclusion = 'unverified'
        elif saved == 'pending':
            conclusion = 'reconcile'
        else:
            conclusion = 'matched' if observed == saved else 'conflict'
        results.append(dict(repo_id=repo_id, delivery=delivery, state=saved, conclusion=conclusion))
    return results


def _cursor(data, offset):
    return dict(snapshot=sha256(wire([data, offset])).hexdigest(), offset=offset)


def _page(data, cursor):
    keys = sorted(tuple(map(int, key.split('/'))) for key in data['receipts'])
    total = len(keys)
    offset = 0
    if cursor is not None:
        require(type(cursor) is dict and cursor.keys() == {'snapshot', 'offset'}
                and type(cursor['snapshot']) is str and type(cursor['offset']) is int,
                'invalid audit page cursor')
        offset = cursor['offset']
        require(0 < offset < total and offset % PAGE_SIZE == 0 and cursor == _cursor(data, offset),
                'audit page cursor does not match the checkpoint')
    boundary = offset + PAGE_SIZE
    ids = [dict(repo_id=repo_id, delivery=delivery) for repo_id, delivery in keys[offset:boundary]]
    return dict(total=total, offset=offset, ids=ids,
                next_cursor=_cursor(data, boundary) if boundary < total else None)


def _unchanged(read, expected):
    if wire(read()) != expected:
        raise ReceiptConflict('PR checkpoint changed during page audit')


def page(directory, instance, *, cursor=None):
    """List the delivery IDs of one fixed page in the existing checkpoint."""
    with _checkpoint_reader(directory, instance) as (_, read):
        data = read()
        result = _page(data, cursor)
        _unchanged(read, wire(data))
        return result


def audit_page(directory, instance, originals, *, query, cursor=None):
    """Verify all originals on one exact page before querying any receipts."""
    require(type(originals) in (list, tuple) and len(originals) <= PAGE_SIZE and callable(query),
            'audit page requires at most 32 original envelopes and one query callback')
    with _checkpoint_reader(directory, instance) as (_, read):
        data = read()
        current = _page(data, cursor)
        verified = _verify(data, originals)
        actual = [dict(repo_id=row[0], delivery=row[1]) for row in verified]
        if actual != current['ids']:
            raise ReceiptConflict('audit originals do not cover the page in checkpoint order')
        expected = wire(data)
        results = _query(verified, query, after_query=lambda: _unchanged(read, expected))
        return dict(total=current['total'], offset=current['offset'], results=results,
                    next_cursor=current['next_cursor'])
