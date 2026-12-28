"""Send or recover one initial unresolved replay report in an isolated Pilot."""
from copy import deepcopy
from http.client import HTTPException
from pathlib import Path
import os
import stat
from tempfile import gettempdir
from uuid import uuid4

from batch_git import exclusive, require, sha
from repair_handoff import _same
from repair_replay import _local, bindings, validate_source
from repair_replay_receipt import (
    LOCK, RESERVED, RESERVATION, canonical, checked_record, directory_identity, entries,
    locations, lock_identity, persist,
)
from repair_replay_relay import SOURCE, _pilot_root, _positive, _receipt, _uuid4


def _cards(current, pilot_root, fields, unresolved):
    root = _pilot_root(current, pilot_root)
    team = current.get('team')
    require(type(team) is dict and _positive(team.get('version'))
            and type(team.get('integration')) is list, 'invalid Pilot integration status')
    views = []
    for identity, digest, issue in (
        (fields['id'], fields['report_sha256'], fields['issue']),
        (fields['next'], fields['next_sha256'], None),
    ):
        rows = [row for row in team['integration'] if type(row) is dict and row.get('id') == identity]
        require(len(rows) == 1, 'original and revised cards must each be unique')
        row = rows[0]
        require(_same(row['id'], identity) and _same(row.get('report_sha256'), digest) and 'issue' in row
                and _same(row['issue'], issue), 'Pilot card does not bind the replay report')
        recorded = 'replay' in row
        require(not recorded or _same(row['replay'], unresolved), 'Pilot replay is not the original unresolved report')
        views.append(recorded)
    require(views[0] == views[1], 'Pilot replay cards disagree')
    return team['version'], views[0], root


def arm_replay(repo, failed, revised, *, issue, query, status, pilot_root, directory, send=None):
    """Persist one original unresolved request or look up the original without resending."""
    require(callable(query) and callable(status) and (send is None or callable(send)),
            'Pilot status and query callbacks and optional send required')
    temporary = Path(gettempdir()).resolve(strict=True)
    pilot_root = _local(pilot_root, stat.S_ISDIR)
    directory = _local(directory, stat.S_ISDIR)
    parent = _local(directory.parent, stat.S_ISDIR)
    require(all(path != temporary and path.is_relative_to(temporary) for path in (parent, pilot_root))
            and not parent.is_relative_to(pilot_root) and not pilot_root.is_relative_to(parent),
            'use dedicated isolated temporary Pilot and startup directories')
    parent_id = directory_identity(parent)
    pilot = directory_identity(pilot_root)
    location = locations(repo, directory)
    fields, packet = bindings(deepcopy(failed), deepcopy(revised), issue)
    digest = sha(canonical(fields))
    intent = parent / f'replay-start-{digest}.intent'
    binding = dict(fields=fields, parent=parent_id, pilot=pilot, location=location)
    body = dict(op='report_replay', **fields, observation=dict(kind='unresolved'))
    unresolved = dict(**fields, observed_sha256=None, state='unresolved', source=SOURCE)
    initial = _cards(status(), pilot_root, fields, unresolved)
    require(initial[2] == pilot, 'selected Pilot fixture identity changed')

    def check_locations():
        require(directory_identity(parent) == parent_id and locations(repo, directory) == location,
                'original replay startup location changed')

    def evidence():
        frame = dict(area='integration_query', body=dict(op='verification_packet', **fields))
        require(_same(query(frame), packet), 'verification packet changed')
        validate_source(repo, packet)
        check_locations()

    check_locations()
    contents = entries(directory)
    fresh = not contents
    require(contents == RESERVED or (fresh and send is not None),
            'original replay startup evidence is missing or incomplete')
    if fresh:
        require(not initial[1] and not os.path.lexists(intent) and entries(parent) == {directory.name},
                'first replay startup requires two unreported cards and an empty dedicated directory')

    def check_intent(original):
        try:
            record = checked_record(intent, 'start_intent', binding,
                                    {'version', 'kind', 'binding', 'request_sha256'})
        except FileNotFoundError:
            raise ValueError('original replay startup intent is missing') from None
        require(record['request_sha256'] == sha(canonical(original)), 'original replay startup intent changed')

    def original_record():
        try:
            record = checked_record(directory / RESERVATION, 'start', binding,
                                    {'version', 'kind', 'binding', 'original'})
        except FileNotFoundError:
            raise ValueError('original replay startup envelope is missing') from None
        original = record['original']
        require(type(original) is dict and original.keys() == {'area', 'request', 'expected', 'body'}
                and _same(original['area'], 'integration') and _uuid4(original['request'])
                and _positive(original['expected']) and _same(original['body'], body),
                'invalid original replay startup envelope')
        check_intent(original)
        return original

    evidence()
    lock_path = directory / LOCK
    if fresh:
        require(_cards(status(), pilot_root, fields, unresolved) == initial,
                'Pilot changed before reserving the original replay startup')
        check_locations()
        require(not entries(directory) and entries(parent) == {directory.name}
                and not os.path.lexists(intent), 'replay startup directory changed before reservation')
        original = dict(area='integration', request=str(uuid4()), expected=initial[0], body=body)
        persist(intent, 'start_intent', binding, request_sha256=sha(canonical(original)))
        with lock_path.open('xb'):
            pass

    locked = lock_identity(lock_path)
    with exclusive(lock_path, existing=True):
        check_locations()
        require(lock_identity(lock_path) == locked and entries(directory) == ({LOCK} if fresh else RESERVED),
                'replay startup lock or directory changed')
        if fresh:
            check_intent(original)
            persist(directory / RESERVATION, 'start', binding, original=original)
        original = original_record()

        def check_original():
            check_locations()
            require(lock_identity(lock_path) == locked and entries(directory) == RESERVED
                    and _same(original_record(), original), 'original replay startup evidence changed')

        if fresh:
            evidence()
            require(_cards(status(), pilot_root, fields, unresolved) == initial,
                    'Pilot changed before sending the original replay startup')
            validate_source(repo, packet)
            check_original()
            try:
                send(deepcopy(original))
            except (OSError, HTTPException):
                pass

        require(_pilot_root(status(), pilot_root) == pilot, 'Pilot changed before original receipt lookup')
        check_original()
        receipt_available = True
        try:
            disposition = _receipt(query, original)
        except (OSError, HTTPException):
            disposition = 'pending'
            receipt_available = False
        if receipt_available:
            evidence()
        version, recorded, actual_pilot = _cards(status(), pilot_root, fields, unresolved)
        require(actual_pilot == pilot and version >= max(initial[0], original['expected'])
                and (not recorded or version > original['expected'])
                and (not receipt_available or recorded == (disposition == 'confirmed')),
                'original replay startup receipt and Pilot cards disagree')
        validate_source(repo, packet)
        check_original()
        return disposition
