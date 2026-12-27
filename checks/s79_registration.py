"""#57. Compare a legacy and current host on synthetic, local pilots.
python -I -B -X utf8 checks/s79_registration.py EXE [--old OLD_EXE] [--browser]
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


def idle(p):
    state = p.status()
    gate = state['team']['gateway']['codex']
    assert not state['busy'] and state['executor_seat']['state'] == 'free'
    assert gate['used'] == 0 and not gate['enabled'] and gate['pending'] is None
    assert not list((p.path / 'runs').iterdir())
    assert all(j['run'] == j['attempt'] == 0 for j in state['items'])
    assert not state['team']['command_center']['audit']['operations']
    return state


def evidence(state, job):
    return state['registration']['jobs'][str(job)]


def example(p, old=False):
    p.action('new', title='原单', detail='只作查答')
    post(p, 'ask', job=1, text='现在进展如何？')
    before = idle(p)
    assert len(before['items']) == 1
    turn, = center(p)['turns']
    assert turn['kind'] == 'ask' and turn['linked'] is None
    fields = dict(job=1, title='合成转单', text='核对独立登记记录')
    cmd = request(p, 'command_center', 'task', **fields)
    assert p.call('team', cmd)['result'] == dict(id=2, job=1, linked=2)
    first = idle(p)
    assert len(first['items']) == 2
    # One deliberate second conversion under a separate request, never a retry on timeout.
    dup = request(p, 'command_center', 'task', **fields)
    assert p.call('team', dup, want=409)['error'] == '已有同一事项，查看关联原单 #2'
    repeated = idle(p)
    for key in ['items', 'revision', 'history']:
        assert first[key] == repeated[key]
    assert first['team']['command_center'] == repeated['team']['command_center']
    entries = [entry['message'] for entry in first['history'] if entry['message'].startswith('目标 2 · ')]
    assert entries == ['目标 2 · 已批准 1 项' if old else '目标 2 · 已登记 1 项']
    req, = [r for r in center(p)['requests'] if r['job'] == 2 and r['active']]
    assert req['approval'] == 'approval'
    if not old:
        row = evidence(first, 2)
        assert (row['label'], row['origin'], row['turn'], row['request']) == ('已登记', 1, 2, req['id'])
        assert row['answer'] is None and row['permit'] is None and row['run'] is None
    answer = dict(key=req['key'], choice='approve', reason='synthetic', limit=3, until=int(time.time())+300)
    assert post(p, 'ballot', answers=[answer]) == dict(answers=[1], activated=False)
    approved = idle(p)
    assert approved['team']['command_center']['permits'] == []
    if old:
        print('Reproduced legacy registration log before any approval. Zero starts.')
        return
    row = evidence(approved, 2)
    assert row['label'] == '已核准' and row['answer'] == 1 and row['permit'] is None
    assert evidence(approved, 1)['label'] == '已登记'
    p.issue(4)
    assert 'registration' not in p.view(4)
    p.action('stop')
    assert p.p.wait(90) == 0
    p.start()
    reopened = idle(p)
    row = evidence(reopened, 2)
    assert row['label'] == '已登记' and row['answer'] is None and row['request'] != req['id']
    assert row['turn'] == 2 and row['origin'] == 1
    post(p, 'analysis', job=1, text='on a separate ticket')
    state = idle(p)
    assert evidence(state, 3)['origin'] == 1 and evidence(state, 3)['label'] == '已登记'
    p.action('new', title='多项', detail='共同条件\n- 第一项\n- 第二项')
    state = idle(p)
    assert any(e['message'] == '目标 4 · 已登记 2 项' for e in state['history'])
    assert all(evidence(state, job)['label'] == '已登记' for job in (4, 5))
    print('PASS registration, questions, duplicate, approval, epoch, group and zero starts')


def check_browser(p, width):
    p.action('new', title='原单', detail='只作查答')
    browser(p, 'registration', width)
    state = idle(p)
    assert len(state['items']) == 2
    center_view = state['team']['command_center']
    assert [(t['kind'], t['linked']) for t in center_view['turns']] == [('ask', None), ('task', 2)]
    assert len(center_view['answers']) == 1 and not center_view['permits']
    assert evidence(state, 2)['label'] == '已核准'


def reopen_legacy(p, exe):
    p.action('stop')
    assert p.p.wait(90) == 0
    p.exe = exe.resolve(strict=True)
    p.start()
    view = idle(p)
    original = '目标 2 · 已批准 1 项'
    assert original in [e['message'] for e in view['history']]
    assert view['registration']['legacy'][original] == '目标 2 · 已登记 1 项（旧版建单记录）'
    assert evidence(view, 2)['label'] == '已登记'
    print('PASS cold upgrade preserved legacy log, explained registration, invalidated old answer')


if __name__ == '__main__':
    parser = ArgumentParser()
    parser.add_argument('exe', type=Path)
    parser.add_argument('--old', type=Path)
    parser.add_argument('--browser', action='store_true')
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('Enable assertions to run registration checks')
    Pilot.request_timeout = 90
    if args.old:
        print('previous', sha256(args.old.read_bytes()).hexdigest())
        with trial(args.old) as pilot:
            example(pilot, old=True)
            reopen_legacy(pilot, args.exe)
    print('current', sha256(args.exe.read_bytes()).hexdigest())
    with trial(args.exe) as pilot:
        example(pilot)
    if args.browser:
        for size in (1280, 360):
            with trial(args.exe) as pilot:
                check_browser(pilot, size)
