"""#56. Read-only projections and explicit notification acknowledgements on new pilots.
python -I -B -X utf8 checks/s79_notices.py EXE [--old OLD] [--browser]
"""
from argparse import ArgumentParser
from hashlib import sha256
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot, trial
from s4b_web import request
from s76 import center, post
from s79_browser import browser


def seed(p):
    p.action('new', title='第一项', detail='明确暂缓')
    p.action('new', title='第二项', detail='只批准申请，禁止启用')
    first, second = center(p)['requests']
    assert first['active'] and second['active']
    response = post(p, 'ballot', answers=[
        dict(key=first['key'], choice='defer', reason='waiting for local evidence'),
        dict(key=second['key'], choice='approve', reason='approval only', limit=3,
             until=int(time.time()) + 600),
    ])
    assert response['activated'] is False
    post(p, 'ballot', answers=[dict(key=second['key'], choice='explain', reason='offline annotation')])
    assert center(p)['unread'] == 5
    return first, second


def business(p):
    state = p.status()
    model = state['team']['command_center']
    assert model['audit']['ok'] and not model['permits'] and not model['audit']['operations']
    assert not state['busy'] and not list((p.path / 'runs').iterdir())
    assert state['executor_seat']['state'] == 'free'
    return (state['items'], state['team']['gateway']['codex'], state['executor_seat'],
            [model[k] for k in ('turns', 'answers', 'requests', 'audit', 'next')],
            model['notice_summary']['open'])


def verify(p):
    first, second = seed(p)
    p.issue(4)
    assert 'command_center' not in p.view(4)
    original = center(p)
    counts = original['notice_summary']['counts']
    assert counts['todo'] == 1 and counts['blocked'] == 1
    assert counts['history'] == 2 and counts['info'] == 1 and counts['escalated'] == 0
    assert [r['lane'] for r in original['notices']] == ['history', 'history', 'blocked', 'todo', 'info']
    assert original['notices'][2]['job'] == first['job'] and original['notices'][3]['job'] == second['job']
    assert original == center(p)
    paired = request(p, 'command_center', 'read', ids=[1, 2])
    offline = request(p, 'command_center', 'read', ids=[3])
    stable = business(p)
    post(p, 'read', actor=4, want=409, ids=[1])
    post(p, 'read', want=409, ids=[1, 6])
    post(p, 'read', want=409, ids=[0])
    post(p, 'read', want=409, ids=[1], reader=1)
    post(p, 'read', want=409, ids=[])
    assert center(p)['unread'] == 5
    assert p.call('team', paired)['result']['marked'] == 2
    head = p.status()['revision']
    assert post(p, 'read', ids=[1, 1, 2]) == dict(marked=0, unchanged=True)
    assert p.status()['revision'] == head and business(p) == stable
    post(p, 'ballot', answers=[dict(key=first['key'], choice='explain', reason='new arrival')])
    assert p.call('team', offline, want=409)['error']
    assert p.call('team', paired)['result'] == {'replay': True}
    assert [n['id'] for n in center(p)['notices'] if not n['read']] == [3, 4, 5, 6]
    stable = business(p)
    assert post(p, 'read', ids=[3, 4, 4, 5])['marked'] == 3
    snapshot = center(p)
    assert snapshot['unread'] == 1 and not snapshot['notices'][-1]['read']
    assert snapshot['notice_summary']['counts']['todo'] == 1
    assert snapshot['notice_summary']['counts']['blocked'] == 1
    assert stable == business(p)
    print('PASS shared principal, stale confirm, replay, explicit selection, no dispatch or business change')
    p.action('stop')
    assert p.p.wait(90) == 0
    p.start()
    reopened = center(p)
    assert reopened['unread'] == 3
    assert post(p, 'read', ids=[6])['marked'] == 1
    assert [n['id'] for n in center(p)['notices'] if not n['read']] == [7, 8]
    after = center(p)
    assert after['notice_summary']['counts']['todo'] == 2
    assert all(notice['lane'] == 'history' for notice in after['notices'][:6])
    business(p)
    print('PASS old confirmation did not consume new requests after epoch rollover')


def upgrade(p, exe):
    seed(p)
    prior = post(p, 'read', ids=[1, 3])
    assert prior['marked'] == 2
    original = center(p)
    assert 'notice_summary' not in original
    p.action('stop')
    assert p.p.wait(90) == 0
    p.exe = exe.resolve(strict=True)
    p.start()
    upgraded = center(p)
    refs = ('id', 'event', 'source', 'kind', 'time', 'read')
    expected = [[n[k] for k in refs] for n in original['notices']]
    assert expected == [[n[k] for k in refs] for n in upgraded['notices'][:5]]
    assert upgraded['unread'] == 5
    assert post(p, 'read', ids=[2, 4, 5])['marked'] == 3
    assert center(p)['unread'] == 2 and center(p)['notice_summary']['counts']['todo'] == 2
    business(p)
    print('PASS old notices and controller confirmations preserved, new requests remain distinct')


if __name__ == '__main__':
    parser = ArgumentParser()
    parser.add_argument('exe', type=Path)
    parser.add_argument('--old', type=Path)
    parser.add_argument('--browser', action='store_true')
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('Enable assertions to check the disposable pilot')
    Pilot.request_timeout = 90
    if args.old:
        print('previous', sha256(args.old.read_bytes()).hexdigest())
        with trial(args.old) as pilot:
            upgrade(pilot, args.exe)
    print('current', sha256(args.exe.read_bytes()).hexdigest())
    with trial(args.exe) as pilot:
        verify(pilot)
    if args.browser:
        for width in (1280, 360):
            with trial(args.exe) as pilot:
                seed(pilot)
                before = business(pilot)
                browser(pilot, 'notices', width)
                assert center(pilot)['unread'] == 0 and business(pilot) == before
