"""#55. Compare actual claims with queue, local answers and scheduler in fresh pilots.

python -I -B -u -X utf8 checks/s79_queue.py EXE S7_FIXTURE_EXE
"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, scoped_budget, trial
from s76 import check_advice
from s77 import need, requires, send
from s79_dispatch import wait_receipts


def queue(state):
    rows = state['team']['resource_center']['queue']
    chosen = [r['job'] for r in rows if r['selected']]
    assert chosen == ([state['scheduler']['item']] if rows else [])
    for row in rows:
        hint = state['team']['command_center']['next'][str(row['job'])]
        for k in ('selected', 'eligible', 'queue_barrier', 'barrier_state', 'after', 'scope_conflict'):
            assert hint.get(k) == row.get(k), (row['job'], k)
    return {row['job']: row for row in rows}


def accepted_work(p, job, count):
    wait_receipts(p, count)
    deadline = time.monotonic() + 90
    while True:
        state = p.status()
        item = state['items'][job-1]
        assert not state['issue'] and item['state'] not in ('blocked', 'uncertain', 'returned')
        if item['state'] == 'acceptance':
            break
        if time.monotonic() > deadline:
            raise TimeoutError((job, item['state']))
        time.sleep(.15)
    assert native(state)['used'] == count == len(calls(p))
    assert state['scheduler']['item'] == job and state['scheduler']['state'] == 'acceptance'
    assert native(state)['pending'] is None and state['executor_seat']['state'] == 'free'
    trace = state['team']['command_center']['audit']
    assert trace['ok'] and item['author'] != item['reviewer']
    steps = [r for r in trace['operations'] if r['job'] == job and r['event'] == 'reserved']
    assert [r['phase'] for r in steps] == ['work', 'check', 'review']
    assert [r['run'] for r in steps] == [n for n, _, _ in calls(p)[-3:]]
    for step in steps:
        path = p.path / 'runs' / str(step['run'])
        result = json.loads((path / 'result.json').read_bytes())
        assert (path / 'started').is_file() and result['run'] == step['run'] and not result['fault']
    return state


def setup(p, ordered=False):
    """Leave the selected job waiting for acceptance. Return its current status."""
    p.request_timeout = 90
    assert not p.status()['items'] and p.status()['mode'] == 'pilot'
    for label in ('S7-A2', 'S7-B1'):
        p.action('new', title=label, detail=label)
    order = [2, 1] if ordered else [1, 2]
    if ordered:
        p.call('team', request(p, 'planning', 'order', version=0, groups=order, reason='trial order'))
    scoped_budget(p, 6, groups=order)
    state = accepted_work(p, order[0], 3)
    rows = queue(state)
    assert list(rows) == order
    first, second = order
    assert rows[first]['selected'] and not rows[first]['eligible']
    assert rows[second]['queue_barrier'] == first and rows[second]['barrier_state'] == 'acceptance'
    assert not rows[second]['eligible'] and not state['items'][second-1]['run']
    assert native(state)['remaining'] == 3
    return state


def sign(p, state):
    job = state['items'][state['scheduler']['item']-1]
    p.action('accept', id=job['id'], run=job['run'], attempt=job['attempt'])


def handoff(p, ordered):
    state = setup(p, ordered)
    first = state['scheduler']['item']
    second = 3-first
    hint = check_advice(p, second, 'waiting', '下一步？')
    assert f'#{first}' in hint['text'] and '签收' in hint['text']
    assert not hint['eligible'] and not hint['selected']
    time.sleep(1.1)
    assert len(calls(p)) == 3 and p.status()['items'] == state['items']
    sign(p, state)
    state = accepted_work(p, second, 6)
    assert list(queue(state)) == [second]
    sign(p, state)
    assert not queue(p.status())
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 签收屏障与实际操作顺序', first, second, '无越过或补发')


def blocked(p):
    p.request_timeout = 90
    for label in ('S7-A2', 'S7-B1', 'S7-A1'):
        p.action('new', title=label, detail=label)
    p.action('pause')
    send(p, 'depend', job=1, after=[3], reason='first waits for third')
    scoped_budget(p, 9, groups=[1, 3], want=409)
    scoped_budget(p, 9, groups=[1, 2, 3])
    requires(p, 2, need('unregistered'))
    assert all(r['reason'] == '已停派' for r in queue(p.status()).values())
    assert not calls(p)
    p.action('resume')
    deadline = time.monotonic() + 22
    while not calls(p):
        if time.monotonic() > deadline:
            raise TimeoutError('waiting for original operation')
        time.sleep(.1)
    running = p.status()
    rows = queue(running)
    assert rows[3]['selected'] and running['items'][2]['state'] == 'running'
    assert native(running)['pending'] == running['items'][2]['run'] == calls(p)[0][0]
    assert rows[1]['after'] == [3] and rows[2]['reason'] == '待登记'
    (p.work / 'release-first').touch()
    state = accepted_work(p, 3, 3)
    assert queue(state)[1]['after'] == [3]
    sign(p, state)
    sign(p, accepted_work(p, 1, 6))
    state = p.status()
    assert queue(state)[2]['reason'] == '待登记'
    assert state['scheduler']['state'] == 'resource' and state['scheduler']['item'] == 2
    assert check_advice(p, 2, 'resource', '下一步？')['reason'] == '待登记'
    assert len(calls(p)) == 6
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 非连续范围拒绝，停令、在途、未签前置和缺池各自可查')


if __name__ == '__main__':
    exe, fixture = (Path(path).resolve(strict=True) for path in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('须启用断言并使用独立编译的合成执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    for scenario in (lambda p: handoff(p, False), lambda p: handoff(p, True), blocked):
        trial(exe, fixture, digest, scenario)
