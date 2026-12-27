"""S7.6e 本机隔离验收。真实宿主，仅让 checks/s7_fixture.rs 生成合成回件。

python -I -B -X utf8 checks/s76_permits.py EXE FIXTURE_EXE
"""
import argparse
from hashlib import sha256
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import (MARKER, approval, calls, check_runs, native, quiet,
                       scoped_budget, trial, wait_for)
from s76 import center, post


def current(p):
    rows = [r for r in center(p)['requests'] if r['active'] and r['kind'] == 'dispatch']
    assert [r['group'] for r in rows] == [1, 2]
    return rows


def approve(p, rows, limit, until):
    before = p.status()
    answers = [dict(key=r['key'], choice='approve', reason='仅试验夹具',
                    limit=limit, until=until) for r in rows]
    result = post(p, 'ballot', answers=answers)
    assert result['activated'] is False and len(result['answers']) == len(rows)
    assert native(p.status()) == native(before)
    return result['answers']


def refuse(p, op, **fields):
    before = p.status()
    post(p, op, 409, **fields)
    after = p.status()
    assert before['revision'] == after['revision'] and before['items'] == after['items'], op
    assert before['executor_seat'] == after['executor_seat'] and native(before) == native(after), op
    for name in ('answers', 'permits'):
        assert before['team']['command_center'][name] == after['team']['command_center'][name], op


def exercise(p):
    p.action('new', title='试验队首', detail='S7-A1')
    p.action('new', title='试验后继', detail='S7-A2')
    first, second = current(p)
    until = int(time.time()) + 600
    head = dict(keys=[first['key']], limit=3, until=until - 30, evidence='合成执行器，仅队首')
    refuse(p, 'activate', **head)
    original = approve(p, [first], 3, until)
    for change in (dict(limit=4), dict(until=until + 1), dict(keys=[first['key'], second['key']]),
                   dict(keys=head['keys'] * 2), dict(evidence='')):
        refuse(p, 'activate', **{**head, **change})
    approval(p, 0, 1)

    # 第一次制作受 release-first 阻挡，确定在同一张原票上检查重复启用、撤销和回件。
    grant = request(p, 'command_center', 'activate', **head)
    p.call('team', grant)
    state = wait_for(p, lambda s: s['busy'] and (p.work / 'fixture.calls').is_file(), '实领队首')
    run = state['items'][0]['run']
    seat = state['executor_seat']
    assert seat['state'] == 'held' and seat['fence'] == 1
    assert run == seat['run'] == native(state)['pending'] and native(state)['used'] == 1
    assert native(state)['remaining'] == 2 and native(state)['groups'] == [1]
    permit, = center(p)['permits']
    assert permit['op'] == 'activate' and permit['answers'] == original
    assert permit['actor'] == 1 and permit['epoch'] == state['team']['gateway']['epoch']
    assert permit['groups'] == [1] and permit['limit'] == 3 and permit['until'] == head['until']
    assert p.call('team', grant)['result'] == {'replay': True}
    refuse(p, 'activate', **head)
    refuse(p, 'narrow', groups=[1], limit=1, until=until - 60, evidence='在途不能重批')
    scoped_budget(p, 3, groups=[1], want=409)
    revoke = request(p, 'command_center', 'withdraw', evidence='停止新派发，保留原票')
    p.call('team', revoke)
    withdrawn = p.status()
    assert withdrawn['executor_seat'] == seat and native(withdrawn)['pending'] == run
    assert native(withdrawn)['remaining'] == 0 and native(withdrawn)['used'] == 1
    assert center(p)['permits'][-1]['op'] == 'withdraw'
    (p.work / 'release-first').touch()
    wait_for(p, lambda s: s['items'][0]['phase'] == 'check', '撤销后收回原件')
    received = approval(p, 1, 1)
    assert received['items'][0]['run'] == run and received['items'][0]['candidate'] == 'candidate-S7-A1'
    assert len(calls(p)) == 1 and calls(p)[0][:2] == (run, 'work')

    # 原单产生新的申请版本。旧批准和旧撤销回执都不能再次改变权限。
    a, b = current(p)
    assert a['job'] == first['job'] and a['key'] != first['key'] and a['run'] == run
    assert a['phase'] == 'check' and not center(p)['requests'][0]['active']
    refuse(p, 'activate', **head)
    assert p.call('team', grant)['result'] == {'replay': True}
    assert native(p.status()) == native(received)
    approved = approve(p, [a, b], 6, until)
    both = dict(keys=[a['key'], b['key']], limit=5, until=until - 60, evidence='两项共用一次核准')
    for keys in ([b['key']], list(reversed(both['keys']))):
        refuse(p, 'activate', **dict(both, keys=keys))
    post(p, 'activate', **both)

    # 仅观察夹具结果文件，直到自检与独验均已交回，期间没有客户端轮询。
    deadline = time.monotonic() + 25
    while len(list((p.path / 'runs').glob('*/result.json'))) < 3:
        if time.monotonic() >= deadline:
            raise TimeoutError('无人轮询时未沿原单完成自检与独验')
        time.sleep(.1)
    wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '待签收')
    state = quiet(p, 3)
    check_runs(p, state, 1)
    assert state['scheduler']['state'] == 'acceptance' and state['items'][1]['run'] == 0
    assert native(state)['groups'] == [1, 2] and native(state)['remaining'] == 3
    assert center(p)['permits'][-1]['answers'] == approved
    assert p.call('team', revoke)['result'] == {'replay': True}
    assert native(p.status()) == native(state)

    # 已预扣两次，新申请号也不能重置余量。收窄后签收队首，后继必须继续等待。
    child = dict(groups=[1], limit=2, until=until - 120, evidence='缩至队首与两次')
    for change in (dict(groups=[2]), dict(limit=4), dict(until=until - 30)):
        refuse(p, 'narrow', **{**child, **change})
    post(p, 'narrow', **child)
    narrowed = native(p.status())
    assert narrowed['groups'] == [1] and narrowed['until'] == child['until']
    assert narrowed['remaining'] == 2 and narrowed['used'] == 3
    for change in (dict(groups=[1, 2]), dict(limit=3), dict(until=until - 60)):
        refuse(p, 'narrow', **{**child, **change})
    permits = center(p)['permits']
    assert [r['op'] for r in permits] == ['activate', 'withdraw', 'activate', 'narrow']
    assert len(set(r['id'] for r in permits)) == len(permits)
    job = state['items'][0]
    p.action('accept', id=job['id'], attempt=job['attempt'], run=job['run'])
    final = approval(p, 3, 2)
    assert final['items'][0]['state'] == 'done' and final['items'][1]['run'] == 0
    assert native(final)['remaining'] == 2 and native(final)['groups'] == [1]
    check_runs(p, final, 1)
    p.action('stop')
    assert p.p.wait(15) == 0
    print('S76E pilot passed. Original receipt retained, 3 calls and tickets, successor out of scope.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    args = parser.parse_args()
    exe, fixture = args.exe.resolve(strict=True), args.fixture.resolve(strict=True)
    if not __debug__ or exe.samefile(fixture) or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('请启用断言并指定独立编译的 checks/s7_fixture.rs 假执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    trial(exe, fixture, digest, exercise)


if __name__ == '__main__':
    main()
