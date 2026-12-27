"""#68. Fresh disposable pilots, local queries only. No dispatch budget.
python -I -B -X utf8 checks/s79_saved_views.py EXE [--browser]
"""
import argparse
import csv
import hashlib
import io
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot, trial
from s4b_web import request
from s79_browser import browser


SPEC = dict(schema=1, kind='inbox', limit=1, columns=['id', 'summary', 'mode'],
            sort=[dict(field='id', desc=True)], group='mode',
            filter=dict(all=[dict(field='mode', op='eq', value='notice'),
                             dict(field='expired', op='eq', value=False)]))
TEXT = ['=test', ' \u3000+1', '-3', '@a', '\ttab', '\nleading', '\rleading',
        '  \x07=control', 'a,"quoted"\r\ntext', 'X-Workflow-Seat: synthetic']


def seed(p):
    for role in [2, 3]:
        p.team(1, 'inbox_role', role=role, active=True, groups=['trial'])
        p.issue(role)
    until = int(time.time()) + 1200
    for message in [*TEXT, 'other-role-only']:
        p.team(1, 'inbox_send', roles=[3 if message == 'other-role-only' else 2],
               mode='notice', summary=message, material='NOT-IN-ANY-REPORT', until=until)


def read(p, op, who=1, want=200, **args):
    return p.call('team', dict(area='view_query', body=dict(op=op, **args)), who, want).get('result')


def lookup(p, spec, who=1):
    return p.call('team', dict(area='filter', body=spec), who)['result']


def write(p, op, who=1, want=200, **args):
    return p.call('team', request(p, 'saved_views', op, **args), who, want).get('result')


def save(p, name, spec, who=1, want=200):
    page = lookup(p, spec, who)
    return write(p, 'save', who, want, name=name, spec=spec, watermark=page['watermark'])


def check_report(p, fmt, page, ref):
    report = read(p, 'export', 2, **ref, watermark=page['watermark'], format=fmt)
    for field in ('columns', 'version', 'total', 'watermark'):
        assert report[field] == page[field]
    content = report['content']
    assert not any(x in content for x in ['X-Workflow-', 'synthetic', 'NOT-IN-ANY-REPORT',
                                           'other-role-only', 'Private name', p.access, p.seats[2]])
    if fmt == 'json':
        metadata = json.loads(content)
        rows = metadata['rows']
        assert [r['id'] for r in rows] == list(range(len(TEXT), 0, -1))
        assert all(set(r) == set(SPEC['columns']) for r in rows)
        assert [r['summary'] for r in reversed(rows)] == [*TEXT[:-1], None]
    else:
        source = csv.reader(io.StringIO(content, newline=''), strict=True)
        metadata = json.loads(next(source)[0])
        assert next(source) == SPEC['columns']
        rows = list(source)
        assert [int(row[0]) for row in rows] == list(range(len(TEXT), 0, -1))
        assert [row[1] for row in reversed(rows)] == ["'" + t for t in TEXT[:8]] + [TEXT[8], '']
        assert all(len(row) == 3 and row[2] == 'notice' for row in rows)
    assert metadata['view'] == ref and metadata['query'] == SPEC
    assert metadata['total'] == len(rows) == len(TEXT)
    assert all(metadata[k] == page[k] for k in ('columns', 'version', 'watermark'))


def validate(p):
    seed(p)
    primary = lookup(p, SPEC)
    assert primary['total'] == len(TEXT) + 1
    mark = primary['watermark']
    for spec in (dict(SPEC, cursor=primary['next']), dict(SPEC, watermark=mark),
                 dict(SPEC, unknown=True), dict(SPEC, columns=['material'])):
        write(p, 'save', want=409, spec=spec, name='bad', watermark=mark)
    write(p, 'save', want=409, spec=SPEC, name='X-Workflow-Seat: synthetic', watermark=mark)
    write(p, 'save', want=409, spec=SPEC, name='wrong', watermark='wrong')
    read(p, 'list', want=409, actor=1)
    cmd = request(p, 'saved_views', 'save', spec=SPEC, name='Private name', watermark=mark)
    ref = p.call('team', cmd)['result']
    assert ref['version'] == 1
    assert p.call('team', cmd)['result'] == {'replay': True}
    p.call('team', dict(cmd, body=dict(cmd['body'], name='different')), want=409)
    save(p, 'private NAME', SPEC, want=409)
    assert not read(p, 'list', 2)['items']
    read(p, 'open', 2, 409, **ref)
    write(p, 'share', 2, 409, **ref, recipient=3)
    write(p, 'share', want=409, **ref, recipient=999)
    old = ref
    ref = write(p, 'share', **ref, recipient=2)
    assert ref['version'] == 2 and old['id'] == ref['id']
    read(p, 'open', 1, 409, **old)
    read(p, 'open', 3, 409, **ref)
    entry, = read(p, 'list', 2)['items']
    assert 'recipients' not in entry and 'Private name' not in str(entry)
    assert not entry['owned']
    page = read(p, 'open', 2, **ref)['page']
    assert page == lookup(p, SPEC, 2)
    assert page['rows'][0]['id'] == len(TEXT) and page['total'] == len(TEXT)
    before = p.status()['revision']
    for fmt in ('json', 'csv'):
        check_report(p, fmt, page, ref)
    assert before == p.status()['revision']
    read(p, 'open', 2, 409, **ref, cursor=primary['next'])
    next_page = read(p, 'open', 2, **ref, cursor=page['next'])['page']
    assert next_page['rows'][0]['id'] == len(TEXT) - 1
    for invalid in (dict(cursor=page['next']), dict(spec=SPEC), dict(actor=1)):
        read(p, 'export', 2, 409, **ref, format='json', watermark=page['watermark'], **invalid)
    read(p, 'export', 2, 409, **ref, format='csv', watermark=lookup(p, SPEC)['watermark'])
    p.team(1, 'inbox_send', roles=[2], mode='notice', summary='new data', until=int(time.time())+600)
    read(p, 'export', 2, 409, **ref, format='json', watermark=page['watermark'])
    read(p, 'open', 2, 409, **ref, cursor=page['next'])
    fresh = read(p, 'open', 2, **ref)['page']
    assert fresh['total'] == len(TEXT)+1
    current = write(p, 'revoke', **ref, recipient=2)
    read(p, 'export', 2, 409, **ref, format='json', watermark=fresh['watermark'])
    read(p, 'open', 2, 409, **current)
    assert not read(p, 'list', 2)['items']
    print('PASS versioned share, recipient-only rows, metadata, stale cursor, revoke and formula-safe CSV')
    ref = write(p, 'share', **current, recipient=2)
    p.issue(2)
    read(p, 'open', 2, 409, **ref)
    assert read(p, 'list')['items'][0]['recipients'] == [dict(actor=2, active=False)]
    ref = write(p, 'share', **ref, recipient=2)
    p.team(1, 'inbox_role', role=2, active=False, groups=[])
    read(p, 'list', 2, 409)
    read(p, 'open', 2, 409, **ref)
    p.team(1, 'inbox_role', role=2, active=True, groups=['trial'])
    p.issue(2)
    assert not read(p, 'list', 2)['items']
    ref = write(p, 'share', **ref, recipient=2)
    refreshed = lookup(p, SPEC)
    current = write(p, 'replace', **ref, name='New version', spec=SPEC,
                    watermark=refreshed['watermark'])
    assert not read(p, 'list', 2)['items']
    write(p, 'share', want=409, **ref, recipient=2)
    personal = save(p, 'Private to actor', SPEC, who=2)
    read(p, 'open', 1, 409, **personal)
    assert read(p, 'open', 2, **personal)['page'] == lookup(p, SPEC, 2)
    for name, changed in [('numeric identifier', dict(field='id', op='eq', value=2)),
                          ('private text', dict(field='summary', op='contains', value='other-role-only'))]:
        sensitive = save(p, name, dict(SPEC, filter={'not': changed}))
        write(p, 'share', want=409, **sensitive, recipient=2)
    p.action('stop')
    assert p.p.wait(90) == 0
    p.start()
    assert read(p, 'open', **current)['spec'] == SPEC
    assert 'Private to actor' not in str(read(p, 'list'))
    plans = dict(schema=1, kind='plan', columns=['id'], limit=1)
    first = lookup(p, plans)
    data = read(p, 'export', spec=plans, format='json', watermark=first['watermark'])
    assert len(json.loads(data['content'])['rows']) == first['total'] > 1
    assert not p.status()['items'] and not list((p.path/'runs').iterdir())
    print('PASS rotation, role loss, private views, restricted sharing, restart and textual IDs')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('exe', type=Path)
    parser.add_argument('--browser', action='store_true')
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('Enable assertions to check the disposable pilot')
    Pilot.request_timeout = 90
    print('host', hashlib.sha256(args.exe.read_bytes()).hexdigest())
    with trial(args.exe) as p:
        validate(p)
    if args.browser:
        for width in (1280, 360):
            with trial(args.exe) as p:
                seed(p)
                browser(p, 'views', width)
                assert not read(p, 'list', 2)['items']
                assert not p.status()['items'] and not list((p.path/'runs').iterdir())
