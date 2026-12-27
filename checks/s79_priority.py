"""#62. Only fresh pilots, closed channels unless using the synthetic s7_fixture.rs."""
import argparse
from hashlib import sha256
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, scoped_budget, trial, wait_for
from s77 import model, send
from s79_browser import browser


def queue(p):
    return {r['job']:r for r in model(p)['queue']}


def claims(p):
    return [e['detail'] for e in model(p)['events'] if e['op'] == 'ranked_claim']


def jobs(p):
    for i, title in enumerate(('P4 标题', 'P0 标题'), 1):
        p.action('new', title=title, detail=f'S7-A{i}')
    assert [(r['suggested'], r['base'], r['effective']) for r in queue(p).values()] == [(None, 2, 2)] * 2


def guard(p):
    jobs(p)
    p.issue(4)
    before = model(p)['events']
    at = int(time.time())
    fields = dict(job=1, priority=0, urgent=True, until=at+120, reason='synthetic per-job approval')
    send(p, 'rank', 409, 4, **fields)
    for override in [dict(urgent=False), dict(until=at), dict(until=2**64-1), dict(priority=1), dict(priority=1, urgent=False),
                     dict(job=3), dict(reason='')]:
        send(p, 'rank', 409, **(fields | override))
    send(p, 'rank', 409, job=1, priority=0, urgent=True, reason='legacy does not establish expiry')
    assert model(p)['events'] == before
    body = request(p, 'resource_center', 'rank', **fields)
    p.call('team', body)
    old = queue(p)[1]
    receipt = old['approval']
    assert old['effective'] == 0 and not old['priority_blocked']
    assert all(receipt['detail'][key] == value for key,value in (fields | dict(before=2, actor=1)).items())
    p.call('team', body)
    p.call('team', dict(body, body=body['body'] | dict(job=2)), want=409)
    assert len(model(p)['events']) == len(before)+1
    assert queue(p)[2]['approval'] is None
    p.kill()
    p.start()
    assert queue(p)[1]['approval'] == receipt
    send(p, 'rank', job=1, priority=3, urgent=False, reason='standard approval')
    row = queue(p)[1]
    assert row['approval']['detail']['before'] == 0 and row['effective'] == 3
    send(p, 'depend', job=2, after=[1], reason='synthetic prerequisite')
    assert queue(p)[1]['effective'] == 2 and '继承' in queue(p)[1]['rank_reason']
    send(p, 'depend', job=2, after=[], reason='remove edge')
    assert queue(p)[1]['effective'] == 3
    assert not calls(p) and not native(p.status())['used']


def compete(p, second):
    jobs(p)
    # The same misleading P0 title must lose the P2 tie. Only a genuine P1 change may advance #2.
    level = 1 if second else 2
    send(p, 'rank', job=2, priority=level, urgent=False, reason='explicit selection')
    (p.work / 'release-first').touch()
    scoped_budget(p, 3, groups=[1,2])
    first = 2 if second else 1
    wait_for(p, lambda s: s['items'][first-1]['state'] == 'acceptance', 'accepted ranked candidate')
    rows = claims(p)
    assert [r['job'] for r in rows] == [first]*3 and [r['run'] for r in rows] == [c[0] for c in calls(p)]
    assert [r['phase'] for r in rows] == ['work','check','review']
    assert rows[0]['base'] == rows[0]['effective'] == level and rows[0]['order'] is not None
    assert bool(rows[0]['approval_event']) == second
    assert native(p.status())['used'] == 3


def expiry(p):
    p.action('new', title='urgent sample', detail='S7-A1')
    until = int(time.time()) + 6
    send(p,'rank',job=1,priority=0,urgent=True,until=until,reason='expiry during production')
    scoped_budget(p, 3, groups=[1])
    busy = wait_for(p,lambda s: len(calls(p)) == 1,'first ticket')
    first = calls(p)[0][0]
    assert native(busy)['pending'] == first and native(busy)['used'] == 1
    time.sleep(max(0,until-time.time()) + .25)
    row = queue(p)[1]
    assert row['priority_blocked'] and row['claim']['detail']['run'] == first and row['effective'] == 0
    assert native(p.status())['pending'] == first
    (p.work / 'release-first').touch()
    done = wait_for(p,lambda s: native(s)['pending'] is None, 'original returned')
    assert done['items'][0]['phase'] == 'check' and done['items'][0]['state'] == 'queued'
    assert queue(p)[1]['effective'] is None and queue(p)[1]['reason'] == '优先级待核定'
    assert len(claims(p)) == len(calls(p)) == native(done)['used'] == 1
    send(p,'rank',job=1,priority=2,urgent=False,reason='resume under standard level')
    wait_for(p,lambda s:s['items'][0]['state']=='acceptance','original completed')
    rows = claims(p)
    assert [r['base'] for r in rows] == [0,2,2] and [r['run'] for r in rows] == [c[0] for c in calls(p)]


def ui_check(p, width):
    p.action('new', title='P0 标题', detail='S7-A1')
    browser(p, 'priority', width)
    assert [(r['detail']['before'],r['detail']['priority']) for r in model(p)['events'] if r['op']=='rank']==[(2,0),(0,1)]
    assert not calls(p) and not native(p.status())['used']


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--chrome', action='store_true')
    args = parser.parse_args()
    exe, fixture = args.exe.resolve(strict=True), args.fixture.resolve(strict=True)
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Use assertions and an independent s7_fixture.rs binary')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest(),flush=True)
    for example in [guard, lambda p: compete(p,False), lambda p: compete(p,True), expiry]:
        trial(exe,fixture,digest,example)
    print('PASS #62 rank evidence, actual tie and P1 order, in-flight P0 expiry, original ticket and resumption.',flush=True)
    if args.chrome:
        for width in (1280,360):
            trial(exe,fixture,digest,lambda p: ui_check(p,width))
