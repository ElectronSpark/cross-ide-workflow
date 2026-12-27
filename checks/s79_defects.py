"""#59. Five synthetic revisions, one original job, no real worktree.
python -I -B -u -X utf8 checks/s79_defects.py EXE FIXTURE_EXE TOOLS_JSON
"""
from hashlib import sha256
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import calls, native
from s79_browser import browser
from s79_validation import (advance, authorize, catalog, configure, revise,
                            validation_trial, wait_result)


def defects(p, actor=1, want=200):
    return p.call('team', dict(area='defect_query', body=dict(op='catalog')),
                  actor=actor, want=want).get('result')


def history(p):
    p.action('new', title='S7-A1', detail='S7-A1')
    p.issue(4)
    first = authorize(p, 1)
    job = advance(p)
    old = wait_result(p, first)
    assert old['trusted'] and old['status'] == 'failed'
    for options, status in [({}, 'passed'), (dict(cause='duplicate'), 'failed'),
                            (dict(failing=True), 'failed'), (dict(cause='other'), 'failed')]:
        commit = revise(p, **options)
        configure(p, p.tools, commit)
        ticket = authorize(p, 1)
        record = wait_result(p, ticket)
        assert record['commit'] == commit and record['run'] == job['run']
        assert record['trusted'] and record['status'] == status
        assert record['reclaimed'] and record['unchanged'] and not record['error']
        assert [(s['kind'], s['passed']) for s in record['steps'] if s['kind'] in ('test', 'gui')] == [
            ('test', status == 'passed'), ('gui', True)]
        print('validation', record['id'], status, commit[:12])
    assert len(calls(p)) == 3 and len(catalog(p)['runs']) == 5


def exercise(p):
    history(p)
    start = p.status()
    original = catalog(p)['runs']
    loaded = defects(p)
    assert loaded['revision'] == start['revision'] and not loaded['rows']
    assert [r['id'] for r in loaded['available']] == [1, 2, 3, 4, 5]
    defects(p, actor=4, want=409)
    opening = dict(job=1, before=1, symptom='example', input='8', expected='9', actual='10',
                   owner='qa', guard='regression', adjacent='adjacent',cause='off by one', failed_plan='offset', limit=2)
    p.call('team', request(p, 'defects', 'open', **opening), actor=4, want=409)
    for bad in [dict(before=2), dict(before=99), dict(job=8), dict(passed=True),
                dict(limit=4), dict(limit=0), dict(input='password=synthetic'), dict(guard='missing'),
                dict(guard='adjacent'), dict(adjacent='regression')]:
        p.call('team', request(p, 'defects', 'open', **{**opening, **bad}), want=409)
    assert p.status()['revision'] == start['revision'] and not defects(p)['rows']
    browser(p, 'defects', 1280)
    result = defects(p)
    assert not result['available']
    first, other, again, control = result['rows']
    assert first['state'] == 'verified' and first['version'] == 2
    assert first['before']['id'] == 1 and first['revisions'][0]['evidence']['id'] == 2
    assert [r['links'][0]['kind'] for r in (other, again, control)] == [
        'different_cause', 'recurrence', 'unrelated']
    assert len(result['events']) == 8
    p.call('team', request(p, 'defects', 'open', **opening), want=409)
    p.call('team', request(p, 'defects', 'link', id=3, version=1, other=1,
                           kind='recurrence', reason='stale'), want=409)
    assert defects(p) == result and catalog(p)['runs'] == original
    end = p.status()
    assert end['items'] == start['items'] and end['items'][0]['state'] == 'acceptance'
    assert native(end) == native(start) and len(calls(p)) == 3
    p.action('stop')
    assert p.p.wait(90) == 0
    p.start()
    browser(p, 'defects', 390)
    assert defects(p)['rows'] == result['rows'] and len(calls(p)) == 3
    assert catalog(p)['runs'] == original
    print('PASS same symptom, different causes, confirmed recurrence, unrelated control, original job unchanged')


if __name__ == '__main__':
    exe, fixture, tools = (Path(path).resolve(strict=True) for path in sys.argv[1:])
    print('host', sha256(exe.read_bytes()).hexdigest(), 'fixture', sha256(fixture.read_bytes()).hexdigest())
    with validation_trial(exe, fixture, tools, failing=True) as p:
        exercise(p)
