"""Reconcile original repair commands through the caller's read-only receipt query."""
from http.client import HTTPException
import json
import re


_ORIGINAL = {'area', 'request', 'expected', 'body'}
_BODY = {
    'submit_repair': {'op', 'id', 'grant', 'evidence'},
    'verify_repair': {'op', 'id', 'ticket', 'passed', 'evidence'},
}
_REQUEST = re.compile(r'[0-9a-fA-F-]{36}')
_MAX_ORIGINAL = 64 * 1024
_MAX_U64 = 2**64 - 1


def _shape(value, fields):
    return (type(value) is dict and len(value) == len(fields)
            and all(type(key) is str and key in fields for key in value))


def _u64(value):
    return type(value) is int and 0 <= value <= _MAX_U64


def _original_copy(original):
    if not _shape(original, _ORIGINAL):
        raise ValueError('invalid original repair envelope')
    area, request, expected, body = (original[key] for key in ('area', 'request', 'expected', 'body'))
    if (type(area) is not str or area != 'resource_center'
            or type(request) is not str or _REQUEST.fullmatch(request) is None
            or not _u64(expected) or type(body) is not dict):
        raise ValueError('invalid original repair envelope')
    op = body.get('op')
    if type(op) is not str or op not in _BODY or not _shape(body, _BODY[op]):
        raise ValueError('invalid original repair action')
    proof = 'grant' if op == 'submit_repair' else 'ticket'
    if (not _u64(body['id']) or not _u64(body[proof]) or type(body['evidence']) is not str
            or (op == 'verify_repair' and type(body['passed']) is not bool)):
        raise ValueError('invalid original repair action fields')
    if len(body['evidence']) > _MAX_ORIGINAL:
        raise ValueError('original repair envelope exceeds size limit')

    # All validated fields are immutable JSON scalars. Copy both objects before any callbacks.
    snapshot = dict(original, body=dict(body))
    try:
        size = len(json.dumps(snapshot, ensure_ascii=False, separators=(',', ':')).encode('utf-8'))
    except UnicodeEncodeError:
        raise ValueError('original repair envelope contains invalid Unicode') from None
    if size > _MAX_ORIGINAL:
        raise ValueError('original repair envelope exceeds size limit')
    return snapshot


def _disposition(response, request):
    if type(response) is not tuple or len(response) != 2 or type(response[0]) is not int:
        return 'blocked'
    status, reply = response
    if 500 <= status <= 599:
        return 'pending'
    if status != 200 or not _shape(reply, {'ok', 'result'}) or reply['ok'] is not True:
        return 'blocked'
    result = reply['result']
    if (not _shape(result, {'request', 'found', 'accepted'})
            or type(result['request']) is not str or result['request'] != request):
        return 'blocked'
    if result['found'] is False and result['accepted'] is None:
        return 'pending'
    if result['found'] is True and type(result['accepted']) is bool:
        return 'accepted' if result['accepted'] else 'rejected'
    return 'blocked'


def reconcile(originals, *, query):
    """Validate all 1–16 envelopes and query each once, preserving input order.

    The caller supplies a query for the actor that owns the original envelopes.
    Invalid input raises ValueError before any query. There is no send or retry path.
    """
    if type(originals) not in (list, tuple) or not 1 <= len(originals) <= 16 or not callable(query):
        raise ValueError('provide 1 to 16 original repair envelopes and a query callback')
    batch = [_original_copy(original) for original in originals]
    requests = [original['request'] for original in batch]
    if len(set(requests)) != len(batch):
        raise ValueError('duplicate original request number')

    results = []
    for original, request in zip(batch, requests):
        try:
            response = query(dict(area='receipt_query', body=original))
        except (OSError, HTTPException):
            results.append('pending')
        except (json.JSONDecodeError, UnicodeDecodeError):
            results.append('blocked')
        else:
            results.append(_disposition(response, request))
    return results
