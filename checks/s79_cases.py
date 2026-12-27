"""#76 正式候选逐条作为输入。仅在临时 pilot 使用合成执行器。"""
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, scoped_budget, trial, wait_for
from s76 import post
from s79_rollout import change


CASES = json.loads(r'''[
  {"case":"无停令无额度无在途时改序成功","order":[4,1,3],"result":"accept","starts":0},
  {"case":"遗漏挂起目标3","order":[4,1],"result":"reject","starts":0},
  {"case":"重复目标号1","order":[4,1,1,3],"result":"reject","starts":0},
  {"case":"误用子单2作为目标","order":[4,1,2,3],"result":"reject","starts":0},
  {"case":"使用旧计划版本","order":[4,1,3],"result":"reject","starts":0},
  {"case":"仍有可用旧额度","order":[4,1,3],"result":"reject","starts":0},
  {"case":"已有在途任务","order":[4,1,3],"result":"reject","starts":0},
  {"case":"目标4须等待目标1却排在其前","order":[4,1,3],"result":"reject","starts":0},
  {"case":"重复提交同一成功请求","order":[4,1,3],"result":"replay","starts":0}
]''')


def setup(p):
    p.request_timeout = 60
    for title, text in [('A', '- S7-A1\n- S7-A2'), ('B', 'S7-B1'), ('C', 'S7-A2')]:
        p.action('new', title=title, detail=text)
    p.team(1, 'move', id=3, column='hold', version=p.status()['items'][2]['plan']['version'])
    s = p.status()
    assert s['team']['planning']['groups'] == [1, 3, 4]
    assert s['items'][1]['group'] == 1 and s['items'][2]['plan']['held']


def check(p, n, repeat=None):
    case = CASES[n - 1]
    cmd = repeat or change(p, case['order'])
    before = p.status()
    used = native(before)['used']
    assert used == (1 if n == 7 else 0)
    if case['result'] == 'reject':
        why = p.call('team', cmd, want=409)['error']
        assert {5: '计划版本', 6: '通道额度', 7: '在途', 8: '前置'}.get(n, '逐一列出') in why, why
    else:
        result = p.call('team', cmd)['result']
        if case['result'] == 'replay':
            assert result == {'replay': True}
        else:
            assert result['version'] == 1 and not result['dispatched']
    after = p.status()
    plan = after['team']['planning']
    assert after['items'] == before['items'] and after['executor_seat'] == before['executor_seat']
    assert native(after)['used'] - used == case['starts'] == 0
    assert plan['version'] == int(n in [1, 5, 9])
    assert plan['groups'] == ([4, 1, 3] if plan['version'] else [1, 3, 4])
    assert after['team']['command_center']['audit']['ok']
    if n != 1:
        assert before['revision'] == after['revision']
    print(n, case['result'], 'additional starts 0', flush=True)
    return cmd


def exercise(p):
    setup(p)
    for i in [2, 3, 4]:
        check(p, i)
    scoped_budget(p, 3, groups=[4])
    check(p, 6)
    post(p, 'withdraw', evidence='end of synthetic test')
    for edges in [[1], []]:
        p.call('team', request(p, 'resource_center', 'depend', job=4, after=edges, reason='synthetic'))
        if edges:
            check(p, 8)
    cmd = check(p, 1)
    check(p, 5)
    check(p, 9, cmd)
    assert not any((p.path / 'runs').iterdir())


def pending(p):
    setup(p)
    scoped_budget(p, 3, groups=[1])
    wait_for(p, lambda s: s['busy'] and bool(calls(p)), 'synthetic hold')
    post(p, 'withdraw', evidence='zero remaining, retain original operation')
    assert not native(p.status())['remaining']
    check(p, 7)
    assert len(calls(p)) == 1
    (p.work / 'release-first').touch()
    wait_for(p, lambda s: not s['busy'] and not native(s)['pending'], 'synthetic settlement')
    assert len(calls(p)) == 1 and p.status()['items'][0]['candidate'] == 'candidate-S7-A1'


if __name__ == '__main__':
    exe, fixture = (Path(s).resolve(strict=True) for s in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Requires checks/s7_fixture.rs and assertions')
    digest = sha256(exe.read_bytes()).hexdigest()
    for scenario in (exercise, pending):
        trial(exe, fixture, digest, scenario)
    print('PASS 9/9, no unexpected operations', digest)
