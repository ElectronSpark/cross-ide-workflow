"""Read-only audit of caller-supplied originals against existing PR checkpoints."""
from hashlib import sha256
import json

from pr_receipt import (
    ReceiptConflict, _checkpoint_reader, envelope, invoke, queried, require, wire,
)

PAGE_SIZE = 32


def audit(directory, instance, originals, *, query):
    """Return one bounded, redacted audit result per original, in input order."""
    require(type(originals) in (list, tuple) and 1 <= len(originals) <= 32 and callable(query),
            'audit requires 1 to 32 original envelopes and one query callback')
    with _checkpoint_reader(directory, instance) as (_, read):
        data = read()
        expected = wire(data)
        return _query(_verify(data, originals), query, after_query=lambda: _unchanged(read, expected))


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


def _keys(data):
    return sorted(tuple(map(int, key.split('/'))) for key in data['receipts'])


def _page(data, cursor):
    keys = _keys(data)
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
        raise ReceiptConflict('PR checkpoint changed during receipt audit')


def page(directory, instance, *, cursor=None):
    """List the delivery IDs of one fixed page in the existing checkpoint."""
    with _checkpoint_reader(directory, instance) as (_, read):
        data = read()
        result = _page(data, cursor)
        _unchanged(read, wire(data))
        return result


def _validate_page_inputs(originals, query):
    require(type(originals) in (list, tuple) and len(originals) <= PAGE_SIZE and callable(query),
            'audit page requires at most 32 original envelopes and one query callback')


def _audit_page(data, read, originals, query, current):
    verified = _verify(data, originals)
    actual = [dict(repo_id=row[0], delivery=row[1]) for row in verified]
    if actual != current['ids']:
        raise ReceiptConflict('audit originals do not cover the page in checkpoint order')
    expected = wire(data)
    results = _query(verified, query, after_query=lambda: _unchanged(read, expected))
    return dict(total=current['total'], offset=current['offset'], results=results,
                next_cursor=current['next_cursor'])


def audit_page(directory, instance, originals, *, query, cursor=None):
    """Verify all originals on one exact page before querying any receipts."""
    _validate_page_inputs(originals, query)
    with _checkpoint_reader(directory, instance) as (_, read):
        data = read()
        return _audit_page(data, read, originals, query, _page(data, cursor))


def _progress(data, progress):
    keys = _keys(data)
    total = len(keys)
    require(type(progress) is dict
            and progress.keys() == {'version', 'snapshot', 'total', 'results', 'next_cursor'}
            and type(progress['version']) is int and progress['version'] == 1
            and type(progress['snapshot']) is str and progress['snapshot'] == sha256(wire(data)).hexdigest()
            and type(progress['total']) is int and progress['total'] == total
            and type(progress['results']) is list,
            'audit progress does not match the checkpoint')
    results = progress['results']
    offset = len(results)
    require(0 < offset <= total and (offset == total or offset % PAGE_SIZE == 0),
            'audit progress is not at a page boundary')
    history = []
    for (repo_id, delivery), result in zip(keys, results):
        state = data['receipts'][f'{repo_id}/{delivery}']['state']
        allowed = ('unverified', 'reconcile') if state == 'pending' else ('unverified', 'matched', 'conflict')
        require(type(result) is dict and result.keys() == {'repo_id', 'delivery', 'state', 'conclusion'}
                and type(result['repo_id']) is int and result['repo_id'] == repo_id
                and type(result['delivery']) is int and result['delivery'] == delivery
                and type(result['state']) is str and result['state'] == state
                and type(result['conclusion']) is str and result['conclusion'] in allowed,
                'audit progress history does not match the checkpoint')
        history.append(result.copy())
    cursor = progress['next_cursor']
    if offset == total:
        require(cursor is None, 'completed audit progress must have no cursor')
        return history, None
    require(type(cursor) is dict and cursor.keys() == {'snapshot', 'offset'}
            and type(cursor['snapshot']) is str and type(cursor['offset']) is int
            and cursor == _cursor(data, offset), 'audit progress cursor does not match its history')
    return history, _page(data, cursor)


def resume(directory, instance, progress):
    """Validate trusted caller-held history and describe the next unread page."""
    with _checkpoint_reader(directory, instance) as (_, read):
        data = read()
        _, current = _progress(data, progress)
        _unchanged(read, wire(data))
        return current


def audit_next(directory, instance, originals, *, query, progress=None):
    """Append one page to trusted caller-held history without modifying the checkpoint."""
    _validate_page_inputs(originals, query)
    with _checkpoint_reader(directory, instance) as (_, read):
        data = read()
        history, current = ([], _page(data, None)) if progress is None else _progress(data, progress)
        require(current is not None, 'audit progress is already complete')
        result = _audit_page(data, read, originals, query, current)
        return dict(version=1, snapshot=sha256(wire(data)).hexdigest(), total=result['total'],
                    results=history + result['results'], next_cursor=result['next_cursor'])
