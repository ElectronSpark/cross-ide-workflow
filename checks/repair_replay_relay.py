"""Relay one existing independent replay receipt to an isolated Pilot."""
from copy import deepcopy
from http.client import HTTPException
from pathlib import Path
import os
import stat
from tempfile import gettempdir
from uuid import UUID, uuid4

from batch_git import digest64, exclusive, physical, require, sha
from repair_handoff import _same
from repair_replay import _local
from repair_replay_receipt import (
    LOCK, RESERVED, RESERVATION, checked_record, canonical, directory_identity, entries, locations,
    lock_identity, persist, recover,
)


FIELDS = ('id', 'report_sha256', 'issue', 'next', 'next_sha256')
SOURCE = 'controller_reported_replay'


def _positive(value):
    return type(value) is int and 0 < value < 2**64


def _uuid4(value):
    if type(value) is not str:
        return False
    try:
        identifier = UUID(value)
    except ValueError:
        return False
    return identifier.version == 4 and str(identifier) == value


def _pilot_root(current, pilot_root):
    require(type(current) is dict and current.get('mode') == 'pilot', 'isolated Pilot required')
    require(type(current.get('root')) is str, 'Pilot fixture root required')
    root_path = _local(Path(current['root']), stat.S_ISDIR)
    require(root_path == pilot_root, 'Pilot fixture differs from the selected root')
    return directory_identity(root_path)


def _pilot(status, pilot_root, fields, unresolved, observed):
    current = status()
    root = _pilot_root(current, pilot_root)
    team = current.get('team')
    require(type(team) is dict and _positive(team.get('version'))
            and type(team.get('integration')) is list, 'invalid Pilot integration status')
    views = []
    for identity, digest, issue in [
        (fields['id'], fields['report_sha256'], fields['issue']),
        (fields['next'], fields['next_sha256'], None),
    ]:
        rows = [row for row in team['integration'] if type(row) is dict and row.get('id') == identity]
        require(len(rows) == 1, 'original and revised cards must each be unique')
        row = rows[0]
        require(_same(row['id'], identity) and _same(row.get('report_sha256'), digest)
                and 'issue' in row and _same(row['issue'], issue)
                and 'replay' in row, 'Pilot card does not bind the replay receipt')
        view = row['replay']
        require(_same(view, unresolved) or _same(view, observed), 'Pilot replay conclusion differs')
        views.append(view['state'])
    require(views[0] == views[1], 'Pilot replay cards disagree')
    return team['version'], views[0], root


def _original(outbox, binding, body):
    saved = checked_record(outbox / RESERVATION, 'relay', binding,
                           {'version', 'kind', 'binding', 'original'})['original']
    require(type(saved) is dict and saved.keys() == {'area', 'request', 'expected', 'body'}
            and _same(saved['area'], 'integration') and _uuid4(saved['request'])
            and _positive(saved['expected']) and _same(saved['body'], body),
            'invalid original replay report envelope')
    return saved


def _receipt(query, original):
    result = query(dict(area='receipt_query', body=deepcopy(original)))
    require(type(result) is dict and result.keys() == {'request', 'found', 'accepted'}
            and _same(result['request'], original['request']) and type(result['found']) is bool
            and (type(result['accepted']) is bool if result['found'] else result['accepted'] is None),
            'invalid original replay report receipt')
    if not result['found']:
        return 'pending'
    return 'confirmed' if result['accepted'] else 'rejected'


def relay(repo, failed, revised, *, issue, query, engine, engine_sha256,
          directory, outbox, pilot_root, status, send=None):
    """Send once on opt-in, or check only the original request.

    Use a dedicated temporary parent and retain its sibling intent file.
    Recovery after destruction of that entire parent is outside this fixture.
    """
    require(callable(status) and callable(query) and (send is None or callable(send)),
            'status and query callbacks and optional sending callback required')
    require(isinstance(directory, Path) and isinstance(outbox, Path)
            and directory.name and outbox == directory.with_name(directory.name + '.relay')
            and not directory.is_relative_to(outbox) and not outbox.is_relative_to(directory),
            'relay outbox must be the unique sibling of the replay receipt directory')
    parent = _local(outbox.parent, stat.S_ISDIR)
    temporary = Path(gettempdir()).resolve(strict=True)
    require(parent != temporary and parent.is_relative_to(temporary),
            'relay requires a dedicated isolated temporary parent')
    parent_identity = directory_identity(parent)
    intent_path = outbox.with_name(outbox.name + '.intent')
    selected_pilot = directory_identity(_local(pilot_root, stat.S_ISDIR))
    initial_status = deepcopy(status())
    require(_pilot_root(initial_status, pilot_root) == selected_pilot,
            'selected Pilot fixture identity changed')
    failed, revised = deepcopy(failed), deepcopy(revised)

    def evidence():
        return recover(repo, failed, revised, issue=issue, query=query, engine=engine,
                       engine_sha256=engine_sha256, directory=directory)

    local = evidence()
    require(type(local) is dict and local.keys() == {*FIELDS, 'state', 'source', 'observed_sha256'}
            and local['source'] == 'history' and local['state'] in ('matched', 'different')
            and digest64(local['observed_sha256']), 'a completed local replay receipt is required')
    fields = {key: local[key] for key in FIELDS}
    observed_sha256 = local['observed_sha256']
    conclusion = 'matched' if observed_sha256 == fields['next_sha256'] else 'different'
    require(local['state'] == conclusion, 'local replay conclusion does not match its digest')
    unresolved = dict(**fields, observed_sha256=None, state='unresolved', source=SOURCE)
    observed = dict(**fields, observed_sha256=observed_sha256, state=conclusion, source=SOURCE)
    body = dict(op='report_replay', **fields,
                observation=dict(kind='observed', observed_sha256=observed_sha256))
    receipt_location = locations(repo, directory)
    outbox_location = locations(repo, outbox)

    def check_paths(expected, locked):
        require(directory_identity(parent) == parent_identity
                and locations(repo, directory) == receipt_location
                and locations(repo, outbox) == outbox_location
                and entries(outbox) == expected and lock_identity(outbox / LOCK) == locked,
                'relay receipt, outbox or lock changed')

    initial = entries(outbox)
    fresh = not initial
    require(initial == RESERVED or (fresh and send is not None), 'original relay outbox is missing or incomplete')
    if fresh:
        require(not os.path.lexists(intent_path), 'original relay intent already exists')
    else:
        require(physical(intent_path, stat.S_ISREG, optional=True) is not None,
                'original relay intent is missing and cannot be recreated')
    version, state, pilot = _pilot(lambda: initial_status, pilot_root, fields, unresolved, observed)
    require(pilot == selected_pilot, 'selected Pilot fixture identity changed')
    binding = dict(parent=parent_identity, receipt=receipt_location, outbox=outbox_location,
                   pilot=pilot, replay=local, engine_sha256=engine_sha256)

    def check_intent(original):
        try:
            intent = checked_record(intent_path, 'relay_intent', binding,
                                    {'version', 'kind', 'binding', 'request_sha256'})
        except FileNotFoundError:
            raise ValueError('original relay intent is missing and cannot be recreated') from None
        require(intent['request_sha256'] == sha(canonical(original)), 'original relay intent changed')

    if fresh:
        require(state == 'unresolved', 'first relay requires two unresolved Pilot cards')
        require(directory_identity(parent) == parent_identity
                and locations(repo, directory) == receipt_location
                and locations(repo, outbox) == outbox_location and not entries(outbox)
                and not os.path.lexists(intent_path),
                'relay outbox or intent changed before creating its lock')
        original = dict(area='integration', request=str(uuid4()), expected=version, body=body)
        persist(intent_path, 'relay_intent', binding, request_sha256=sha(canonical(original)))
        check_intent(original)
        with (outbox / LOCK).open('xb'):
            pass
    locked = lock_identity(outbox / LOCK)
    with exclusive(outbox / LOCK, existing=True):
        check_paths({LOCK} if fresh else RESERVED, locked)
        if fresh:
            check_intent(original)
            persist(outbox / RESERVATION, 'relay', binding, original=original)
        original = _original(outbox, binding, body)
        check_intent(original)
        if fresh:
            require(_pilot(status, pilot_root, fields, unresolved, observed) == (version, 'unresolved', pilot),
                    'Pilot changed before the original relay send')
            require(_same(evidence(), local), 'local replay evidence changed before relay')
            check_paths(RESERVED, locked)
            require(_same(_original(outbox, binding, body), original), 'original relay envelope changed')
            check_intent(original)
            try:
                send(deepcopy(original))
            except (OSError, HTTPException):
                pass
        disposition = _receipt(query, original)
        final_version, final, current_pilot = _pilot(status, pilot_root, fields, unresolved, observed)
        require(current_pilot == pilot, 'Pilot fixture changed during relay')
        require(final_version >= max(version, original['expected'])
                and (disposition != 'confirmed' or final_version > original['expected']),
                'Pilot version does not confirm the original relay')
        require(_same(evidence(), local), 'local replay evidence changed during relay')
        require(final == (conclusion if disposition == 'confirmed' else 'unresolved'),
                'original receipt and Pilot replay cards disagree')
        check_paths(RESERVED, locked)
        require(_same(_original(outbox, binding, body), original), 'original relay envelope changed')
        check_intent(original)
        return disposition
