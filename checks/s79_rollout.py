"""S7.9 改序的冷切换与读取下限。只接受两个程序，在新建 pilot 内运行。

python -I -B -X utf8 checks/s79_rollout.py OLD_EXE NEW_EXE
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rollout_drill import check_live, offline, refuse_downgrade, stop
from s4_web import trial
from s4b_web import budget, request


ORIGINAL = [1, 3, 4]  # #2 是 #1 的子单，不能独立改序。
ORDER = [4, 1, 3]
REASON = '演练新序'


def assert_history(p, head, ordered):
    # stop() 已校验整条提交链。在相同快照逐笔核实首次改序和读取下限同事务提交。
    path = p.path / 'backups' / f'snapshot-{head}' / 'records'
    floor = None
    orders = []
    for _, payload in json.loads(path.read_bytes())['entries']:
        for bucket, key, data in json.loads(payload):
            if (bucket, key) == ('office', 'resource_schema'):
                floor = bytes(data)
            if (bucket, key) == ('office', 'v1'):
                current = json.loads(bytes(data)).get('orders', [])
                assert current[:len(orders)] == orders
                orders = current
        assert (floor == b'1+order') == bool(orders)
    assert len(orders) == int(ordered)
    if ordered:
        row, = orders
        assert (row['version'], row['before'], row['groups'], row['reason']) == (1, ORIGINAL, ORDER, REASON)


def check_plan(p, jobs, ordered):
    state = p.status()
    assert state['items'] == jobs and not state['busy'] and not state['issue']
    plan = state['team']['planning']
    assert plan['active'] is ordered and plan['version'] == int(ordered)
    assert plan['groups'] == (ORDER if ordered else ORIGINAL)
    assert plan['reason'] == (REASON if ordered else '')
    assert bool(plan['blocked']) == state['paused']
    assert len(plan['history']) == int(ordered)
    if ordered:
        row, = plan['history']
        assert (row['before'], row['groups'], row['version']) == (ORIGINAL, ORDER, 1)
    gate = state['team']['gateway']['codex']
    assert gate['used'] == 0 and gate['remaining'] == 0 and gate['pending'] is None and not gate['enabled']
    assert state['executor_seat']['state'] == 'free' and not any((p.path / 'runs').iterdir())
    assert not state['team']['resource_center']['leases']
    assert state['team']['command_center']['audit']['ok']


def change(p, groups=ORDER):
    return request(p, 'planning', 'order', version=0, groups=groups, reason=REASON)


def exercise(old, new, digests):
    with trial(old) as p:
        p.request_timeout = 60
        p.action('pause')
        for title, detail in [('A', '- A1\n- A2'), ('B', 'B1'), ('C', 'C1')]:
            p.action('new', title=title, detail=detail)
        for row in p.status()['items']:
            p.team(1, 'move', id=row['id'], version=row['plan']['version'], column='hold')
        budget(p, 0)
        jobs = p.status()['items']
        assert [(j['id'], j['group']) for j in jobs] == [(1, 1), (2, 1), (3, 3), (4, 4)]
        for j in jobs:
            assert j['state'] == 'queued' and j['plan']['held'] and not j['plan']['cancelled']
            assert j['task'] == j['attempt'] == j['run'] == 0
        head = 0
        old_version = check_live(p, digests[old], True, jobs, head)
        for exe in (new, old, new):
            head = stop(p, jobs, p.status()['version'], head)
            assert_history(p, head, False)
            assert offline(p, exe)['head'] == head
            p.exe = exe
            p.start()
            version = check_live(p, digests[exe], True, jobs, head)
            if exe == old:
                assert version == old_version
                continue
            check_plan(p, jobs, False)
            p.call('team', change(p), want=409)  # 停令中拒绝
            p.action('resume')
            p.issue(8)
            p.call('team', change(p), actor=8, want=409)
            for invalid in (ORIGINAL, [4, 1], [4, 1, 1], [4, 2, 3]):
                p.call('team', change(p, invalid), want=409)
            check_plan(p, jobs, False)
            p.action('pause')
        print(old_version, '->', version, 'rollback and re-upgrade retained four held originals')

        p.action('resume')
        # Reject a complete permutation that strands an unfinished predecessor.
        p.call('team', request(p, 'resource_center', 'depend', job=4, after=[1], reason='requires first'))
        assert '前置' in p.call('team', change(p), want=409)['error']
        check_plan(p, jobs, False)
        p.call('team', request(p, 'resource_center', 'depend', job=4, after=[], reason='remove test edge'))
        cmd = change(p)
        stale = change(p, [3, 4, 1])
        result = p.call('team', cmd)['result']
        assert result['version'] == 1 and result['active'] and result['dispatched'] is False
        p.call('team', stale, want=409)
        p.call('team', change(p, [3, 4, 1]), want=409)  # 当前页面版本，过期计划版本
        p.call('team', dict(cmd, body=stale['body']), want=409)  # 同号异文
        assert p.call('team', cmd)['result'] == {'replay': True}
        check_plan(p, jobs, True)
        p.action('pause')
        head = stop(p, jobs, version, head)
        assert_history(p, head, True)
        refuse_downgrade(p, old, 'old reader accepted reordered jobs')
        p.start()
        assert check_live(p, digests[new], True, jobs, head) == version
        check_plan(p, jobs, True)

        # 失权是较早的读取下限，后续失权不能降低已生效的改序下限。
        for role in (2, 3, 4):
            p.team(1, 'inbox_role', role=role, groups=[], active=True)
        p.team(1, 'decision_open', question='pilot', candidate='original', options=['A'],
               voters=[2], required=[2], threshold=1, blind=3, operator=4,
               deadline=int(time.time()) + 3600, budget=1, depth=1)
        p.team(1, 'inbox_role', role=3, groups=[], active=False)
        p.team(1, 'inbox_role', role=3, groups=[], active=True)
        row, = p.view(1)['decisions']['decisions']
        assert row['lost_roles'] == [3] and row['gate'] == 'returned' and row['accepted'] is None
        head = stop(p, jobs, version, head)
        assert_history(p, head, True)
        refuse_downgrade(p, old, 'role loss lowered the reader floor')
        subprocess.run([new, 'restore', p.path, str(head)], cwd=p.work, check=True, timeout=15)
        assert offline(p, new)['head'] == head
        p.start()
        assert check_live(p, digests[new], True, jobs, head) == version
        assert p.view(1)['decisions']['decisions'] == [row]
        assert p.call('team', cmd)['result'] == {'replay': True}
        check_plan(p, jobs, True)
        assert_history(p, stop(p, jobs, version, head), True)
        print('Order saved once. Older status/serve refused. Role loss and order survived restore. Zero starts.')


if __name__ == '__main__':
    if not __debug__:
        sys.exit('请启用 Python 断言')
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('old', type=Path)
    cli.add_argument('new', type=Path)
    args = cli.parse_args()
    old, new = args.old.resolve(strict=True), args.new.resolve(strict=True)
    digests = {exe: sha256(exe.read_bytes()).hexdigest() for exe in (old, new)}
    assert digests[old] != digests[new], '需提供不同的旧版和新版'
    print('old', digests[old], 'new', digests[new])
    exercise(old, new, digests)
