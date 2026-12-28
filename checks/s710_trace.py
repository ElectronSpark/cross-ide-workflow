"""Fresh, isolated pilots only. Run with python -I -B -X utf8 checks/s710_trace.py EXE [--chrome]."""
import argparse
import hashlib
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot, trial
from s4b_web import request
from s79_browser import browser


def read(p):
    state = p.status()
    assert state['mode'] == 'pilot' and p.port != 17836
    assert not state['busy'] and state['executor_seat']['state'] == 'free'
    gate = state['team']['gateway']['codex']
    assert not gate['enabled'] and gate['used'] == 0 and gate['pending'] is None
    assert not any((p.path / 'runs').iterdir())
    assert all(j['attempt'] == j['run'] == 0 for j in state['items'])
    portfolio = state['team']['portfolio']
    audit = portfolio['reconcile']
    assert audit['orphans'] == portfolio['unlinked'] and audit['pending'] == []
    return state


def seed(p):
    assert not read(p)['items']
    for number in (1, 2):
        p.action('new', title=f'合成目标 {number}', detail=f'隔离追溯样本 {number}')
    state = read(p)
    assert [(j['id'], j['group']) for j in state['items']] == [(1, 1), (2, 2)]
    audit = state['team']['portfolio']['reconcile']
    assert audit['orphans'] == [1, 2] and audit['traces'] == []
    checks = {c['key']: c for c in audit['checks']}
    assert checks['goals']['state'] == 'missing' and checks['goals']['matched'] == 0
    assert 'history' not in checks and 'followup' not in checks and not audit['scoped']
    digests = audit['fingerprints']
    assert set(digests) == {'1', '2'} and digests['1'] != digests['2']
    assert all(re.fullmatch('[0-9a-f]{64}', value) for value in digests.values())
    return state


def check_trace(p, original):
    state = read(p)
    assert state['items'] == original['items']
    portfolio = state['team']['portfolio']
    row, = [r for r in portfolio['rows'] if r['id'] == 'S7A']
    assert row['groups'] == [] and row['progress'] == 'planned'
    assert portfolio['unlinked'] == [2] and portfolio['unfinished'] == 2
    trace, = portfolio['reconcile']['traces']
    assert (trace['group'], trace['job'], trace['plan']) == (1, 1, 'S7A')
    check, = [c for c in portfolio['reconcile']['checks'] if c['key']=='goals']
    assert check['state']=='missing' and check['matched']==1 and '#2' in check['detail']
    return state


def unchanged(p, before):
    after = read(p)
    assert after['items'] == before['items']
    for key in ('version', 'portfolio', 'board', 'gateway'):
        assert after['team'][key] == before['team'][key], key


def reopen(p, before):
    p.action('stop')
    assert p.p.wait(90) == 0
    p.start()
    state = check_trace(p, before)
    assert state['team']['portfolio'] == before['team']['portfolio']
    return state


def api(p):
    start = seed(p)
    fingerprints = start['team']['portfolio']['reconcile']['fingerprints']

    def trace(group, **changes):
        body = dict(plan='S7A', group=group, digest=fingerprints[str(group)], reason='合成历史依据')
        return request(p, 'portfolio', 'trace', **(body | changes))

    p.issue(28)
    assert 'portfolio' not in p.view(28)
    p.call('team', trace(1), actor=28, want=409)
    p.call('team', trace(2, digest=fingerprints['1']), want=409)
    p.call('team', trace(2, plan='S7D'), want=409)
    p.call('team', trace(2, reason='  '), want=409)
    unchanged(p, start)

    original = trace(1)
    p.call('team', original)
    saved = check_trace(p, start)
    assert p.call('team', original)['result'] == {'replay': True}
    p.call('team', trace(1), want=409)
    p.call('team', trace(1, plan='S7B'), want=409)
    unchanged(p, saved)
    reopened = reopen(p, saved)
    assert p.call('team', original)['result'] == {'replay': True}
    unchanged(p, reopened)

    p.call('team', request(p, 'portfolio', 'attach', group=2, plan='S7B', reason='合成进度关联'))
    linked = read(p)
    portfolio = linked['team']['portfolio']
    row, = [r for r in portfolio['rows'] if r['id'] == 'S7B']
    assert row['groups'] == [2] and row['progress'] == 'active' and not portfolio['unlinked']
    p.call('team', trace(2), want=409)
    p.call('team', request(p, 'portfolio', 'attach', group=1, plan='S7C', reason='避免抵扣'), want=409)
    unchanged(p, linked)
    goal_check = lambda: next(c for c in read(p)['team']['portfolio']['reconcile']['checks'] if c['key']=='goals')
    assert goal_check()['state']=='matched'
    p.action('new',title='另一张',detail='应自动发现新增未归类目标')
    assert goal_check()['state']=='missing' and goal_check()['detail']=='#3'
    assert len(read(p)['team']['portfolio']['reconcile']['events'])==1
    print('PASS trace API, conflicts, original replay across restart, separate progress, zero starts')


def chrome(p):
    start = seed(p)
    browser(p, 'trace', 1280)
    saved = check_trace(p, start)
    reopened = reopen(p, saved)
    browser(p, 'trace', 360)
    unchanged(p, reopened)
    print('PASS trace browser, one desktop registration, read-only mobile round trip, zero starts')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('exe', type=Path)
    parser.add_argument('--chrome', action='store_true')
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('Enable assertions to run trace checks')
    Pilot.request_timeout = 90
    exe = args.exe.resolve(strict=True)
    print('Test host SHA-256', hashlib.sha256(exe.read_bytes()).hexdigest())
    with trial(exe) as pilot:
        api(pilot)
    if args.chrome:
        with trial(exe) as pilot:
            chrome(pilot)
