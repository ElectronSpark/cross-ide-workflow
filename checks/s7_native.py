"""S7 隔离验收。真实宿主和子进程，模拟模型回件。仅接受独立编译的 s7_fixture.rs。

python -I -B -X utf8 checks/s7_native.py EXE FIXTURE_EXE
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import os
from pathlib import Path
import sys
import tempfile
import time
from unittest.mock import patch
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot
from s4b_web import budget, request


MARKER = 'WORKFLOW_S7_SYNTHETIC_EXECUTOR_ONLY_V1'
LABELS = ('S7-A1', 'S7-A2', 'S7-B1')


def native(state):
    return state['team']['gateway']['codex']


def wait_for(p, predicate, label):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        state = p.status()
        assert not state['issue'], '宿主推进异常'
        assert not any(j['state'] in ('blocked', 'returned', 'uncertain') for j in state['items']), label
        if predicate(state):
            return state
        time.sleep(.08)
    raise TimeoutError(label)


def calls(p):
    log = p.work / 'fixture.calls'
    if not log.is_file():
        return []
    rows = log.read_text(encoding='ascii').splitlines()
    return [(int(n), phase, thread) for n, phase, thread in (row.split() for row in rows)]


def quiet(p, count):
    """留出两个在途复查间隔，核对授权、席位、回件和水位。阻塞时应无定时唤醒。"""
    before = p.status()
    time.sleep(1.2)
    state = p.status()
    assert not state['issue'] and not state['busy']
    assert before['revision'] == state['revision'] and before['items'] == state['items']
    assert native(state)['pending'] is None and native(state)['used'] == count
    assert state['executor_seat']['state'] == 'free'
    assert state['executor_seat']['fence'] == (count or None)
    assert len(calls(p)) == len(list((p.path / 'runs').iterdir())) == count
    return state


def approval(p, count, item):
    state = quiet(p, count)
    assert not state['paused'] and native(state)['enabled'] is False
    schedule = state['scheduler']
    assert schedule['item'] == item and schedule['state'] == 'approval'
    assert schedule['delay_ms'] is None
    return state


def scoped_budget(p, limit, *, want=200, **scope):
    before = p.status()
    body = request(p, 'gateway', 'codex_budget', version=native(before)['version'],
                   until=int(time.time()) + 300, limit=limit, evidence='S7 synthetic scope', **scope)
    p.call('team', body, want=want)
    if want == 409:
        after = p.status()
        assert before['revision'] == after['revision'] and before['items'] == after['items'], scope
        assert native(before) == native(after) and before['executor_seat'] == after['executor_seat'], scope
    return body


def check_runs(p, state, completed):
    records = calls(p)
    runs = [n for n, _, _ in records]
    assert len(runs) == completed * 3 and runs == sorted(set(runs))
    assert {int(d.name) for d in (p.path / 'runs').iterdir()} == set(runs)
    seat = state['executor_seat']
    assert seat['state'] == 'free' and seat['fence'] == len(runs)
    assert native(state)['used'] == len(runs) and native(state)['pending'] is None
    identities = set()
    for i, job in enumerate(state['items'][:completed]):
        work, check, review = records[3 * i:3 * i + 3]
        assert [work[1], check[1], review[1]] == ['work', 'check', 'review']
        assert job['attempt'] == 1 and job['run'] == review[0]
        assert job['author'] == work[2] and job['reviewer'] == check[2] == review[2]
        identities.update((work[2], check[2]))
        assert job['candidate'] == 'candidate-' + LABELS[i]
        assert job['review'] == 'PASS\nverified-' + LABELS[i]
        for run, _, thread in (work, check, review):
            path = p.path / 'runs' / str(run)
            assert (path / 'started').is_file()
            result = json.loads((path / 'result.json').read_text(encoding='utf8'))
            assert result['run'] == run and result['thread'] == thread and not result['fault']
    assert len(identities) == 2 * completed


def interrupted(p):
    # 在试验宿主预留空目录，稳定复现登记成功、启动前创建目录失败。
    (p.work / 'release-first').touch()
    p.action('new', title='S7 recovery', detail='S7-A1')
    state = approval(p, 0, 1)
    first = state['serial'] + 1
    path = p.path / 'runs' / str(first)
    path.mkdir()
    grant = scoped_budget(p, 4, groups=[1], retry_unstarted=True)
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '封存后自动恢复')
    assert (path / 'started').read_bytes() == b'sealed' and not (path / 'result.json').exists()
    rows = calls(p)
    assert [row[1] for row in rows] == ['work', 'check', 'review']
    assert len({row[0] for row in rows}) == 3 and all(row[0] > first for row in rows)
    assert state['items'][0]['attempt'] == 2 and state['items'][0]['candidate'] == 'candidate-S7-A1'
    assert state['executor_seat']['fence'] == 4 and state['executor_seat']['state'] == 'free'
    assert native(state)['used'] == 4 and native(state)['remaining'] == native(state)['retry_left'] == 0
    assert p.call('team', grant)['result'] == {'replay': True}
    assert calls(p) == rows and native(p.status()) == native(state)
    p.action('stop')
    assert p.p.wait(15) == 0
    print('S7c pilot: sealed before launch, 4 charges and 4 tickets, exactly 3 synthetic calls.')


def default_scope(p):
    # 仅核准首个目标。签收后仍有余量，不能将原核准挪给下一个目标。
    (p.work / 'release-first').touch()
    p.action('new', title='S7 first', detail='S7-A1')
    p.action('new', title='S7 next', detail='S7-B1')
    approval(p, 0, 1)
    grant = budget(p, 6)
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '首组等待签收')
    assert native(state)['groups'] == [1] and native(state)['remaining'] == 3
    check_runs(p, state, 1)
    job = state['items'][0]
    p.action('accept', id=job['id'], attempt=job['attempt'], run=job['run'])
    state = approval(p, 3, 2)
    assert state['items'][0]['state'] == 'done'
    other = state['items'][1]
    assert other['state'] == 'queued' and other['attempt'] == other['run'] == other['task'] == 0
    assert native(state)['groups'] == [1] and native(state)['remaining'] == 3
    assert native(state)['until'] > time.time()
    assert p.call('team', grant)['result'] == {'replay': True}
    scoped_budget(p, 3, groups=[1], want=409)
    scoped_budget(p, 3, groups=[2, 1], want=409)
    assert native(approval(p, 3, 2)) == native(state)
    p.action('pause')
    budget(p, 3)
    assert native(p.status())['groups'] == [2]
    budget(p, 0)
    p.action('stop')
    assert p.p.wait(15) == 0
    print('S7c pilot: default scope stayed on group 1 after acceptance, group 2 started no process.')


def exercise(p):
    p.action('pause')
    scoped_budget(p, 9, want=409)
    first = dict(op='new', request=str(uuid.uuid4()), title='S7 group A', detail='- S7-A1\n- S7-A2')
    with ThreadPoolExecutor(max_workers=2) as pool:
        codes = list(pool.map(lambda _: p.call('command', first, want=None), range(2)))
    assert codes == [200, 200]
    p.call('command', dict(first, detail='S7-B1'), want=409)
    p.action('new', title='S7 group B', detail='S7-B1')
    state = p.status()
    assert [(j['id'], j['group']) for j in state['items']] == [(1, 1), (2, 1), (3, 3)]

    # 2 是工单号但不是目标号。错误字段不能悄悄退化为缺省核准。
    for groups in ([], [1, 1], [1, 2], [99], [0], [True], ['1'], 1, None):
        scoped_budget(p, 9, groups=groups, want=409)
    scoped_budget(p, 9, gruops=[3], want=409)
    scoped_budget(p, 9, groups=[1], retry_unstarted=1, want=409)

    # 暂停时授权，在暂停中等到该授权过期。恢复后仍不可派发。
    expiry = int(time.time()) + 3
    grant = request(p, 'gateway', 'codex_budget', version=native(state)['version'],
                    until=expiry, limit=9, evidence='synthetic S7 expiry test')
    p.call('team', grant)
    state = p.status()
    assert state['paused'] and native(state)['remaining'] == 9
    assert native(state)['groups'] == [1]
    assert state['scheduler']['state']=='paused' and state['scheduler']['delay_ms'] is None
    time.sleep(max(0, expiry - time.time()) + .1)
    p.action('resume')
    state = approval(p, 0, 1)
    assert native(state)['until'] == expiry

    # 首次启动后撤销，保留同一原号和在途，原回件仍须收取。
    grant = budget(p, 9)
    state = wait_for(p, lambda s: s['busy'] and (p.work / 'fixture.calls').is_file(), '首单实领')
    run = state['items'][0]['run']
    seat = state['executor_seat']
    assert seat['state'] == 'held' and seat['fence'] == 1
    assert state['scheduler']['state']=='running' and state['scheduler']['progress']['run']==run
    assert run == seat['run'] == native(state)['pending'] and native(state)['used'] == 1
    p.action('pause')
    scoped_budget(p, 8, groups=[1, 3], want=409)
    budget(p, 0)
    assert native(p.status())['pending'] == run
    (p.work / 'release-first').touch()
    wait_for(p, lambda s: s['items'][0]['phase'] == 'check', '暂停期间收取原回件')
    state = quiet(p, 1)
    assert state['paused'] and state['items'][0]['candidate'] == 'candidate-S7-A1'
    p.action('resume')
    assert p.call('team', grant)['result'] == {'replay': True}
    assert native(approval(p, 1, 1))['remaining'] == 0

    # 冷启动不能继承额度，旧回执也不能重新核准。
    p.action('pause')
    grant = budget(p, 8)
    prior = p.status()['team']['gateway']['epoch']
    p.action('stop')
    assert p.p.wait(15) == 0
    p.start()
    state = p.status()
    assert state['paused'] and state['team']['gateway']['epoch'] != prior
    assert p.call('team', grant)['result'] == {'replay': True}
    p.action('resume')
    approval(p, 1, 1)

    # 只批第三号目标，首单不能拿这份额度继续自检，也不能跳过首组。
    other = scoped_budget(p, 8, groups=[3], retry_unstarted=True)
    state = approval(p, 1, 1)
    gate = native(state)
    assert gate['groups'] == [3] and gate['remaining'] == 8 and gate['retry_left'] == 1
    assert state['items'][0]['run'] == run and state['items'][0]['phase'] == 'check'
    assert all(j['attempt'] == j['run'] == 0 for j in state['items'][1:])
    p.call('team', dict(other, body=dict(other['body'], groups=[1, 3])), want=409)
    assert p.call('team', other)['result'] == {'replay': True}
    assert native(p.status()) == gate
    scoped_budget(p, 8, groups=[1, 3])

    # 后两单只由签收解锁。第二组无需人工关掉第一组或再次建单。
    for index in range(3):
        wait_for(p, lambda s: s['items'][index]['state'] == 'acceptance', '逐单等待签收')
        state = quiet(p, 3 * (index + 1))
        assert native(state)['groups'] == [1, 3] and native(state)['retry_left'] == 0
        check_runs(p, state, index + 1)
        jobs = state['items']
        assert all(j['state'] == 'done' for j in jobs[:index])
        assert all(j['state'] == 'queued' and j['run'] == j['attempt'] == 0 for j in jobs[index + 1:])
        job = jobs[index]
        assert job['state'] == 'acceptance'
        assert state['scheduler']['state']=='acceptance' and state['scheduler']['delay_ms'] is None
        accept = dict(op='accept', id=job['id'], attempt=1, run=job['run'], request=str(uuid.uuid4()))
        p.call('command', accept)
        if index == 1:
            # 签收后只查合成回件文件，直到下一组的三次调用完成才再访问宿主。
            deadline = time.monotonic() + 30
            while not (p.path/'runs').exists() or len(list((p.path/'runs').glob('*/result.json'))) < 9:
                if time.monotonic() >= deadline:
                    raise TimeoutError('无客户端时跨组接续失败')
                time.sleep(.1)
        p.call('command', accept)
        p.call('command', first)
    state = quiet(p, 9)
    assert len(state['items']) == 3 and all(j['state'] == 'done' for j in state['items'])
    goals = state['team']['board']['goals']
    assert len(goals) == 2 and all(g['integrated'] and not g['missing'] for g in goals)
    assert native(state)['remaining'] == 0
    check_runs(p, state, 3)
    assert state['scheduler']['state']=='idle' and state['scheduler']['delay_ms'] is None
    p.action('stop')
    assert p.p.wait(15) == 0
    print('S7 pilot: 2 groups, 3 explicit acceptances, 9 synthetic calls, 9 tickets.')
    print('Replay, pause, expiry, revocation, original receipt and epoch rollover passed.')


def trial(exe, fixture, digest, scenario):
    with tempfile.TemporaryDirectory(prefix='workflow-s7-pilot-') as tmp:
        work = Path(tmp)
        root = work / 'source'
        root.mkdir()
        (work / 'fixture-only').write_text(MARKER, encoding='ascii')
        with patch.dict(os.environ, {'WORKFLOW_S7_TEST_ROOT': str(work)}):
            pilot = Pilot(exe, root, work, executor=fixture)
            try:
                pilot.start()
                state = pilot.status()
                assert state['mode'] == 'pilot' and state['pid'] == pilot.p.pid
                assert state['build'] == digest[:12] and not state['items']
                scenario(pilot)
            finally:
                (work / 'release-first').touch(exist_ok=True)
                pilot.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    args = parser.parse_args()
    exe, fixture = args.exe.resolve(strict=True), args.fixture.resolve(strict=True)
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('请启用断言并指定独立编译的 checks/s7_fixture.rs 假执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    trial(exe, fixture, digest, interrupted)
    trial(exe, fixture, digest, default_scope)
    trial(exe, fixture, digest, exercise)


if __name__ == '__main__':
    main()
