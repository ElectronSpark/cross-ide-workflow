"""DeepSeek Harness 本机只读席。python -I -B -X utf8 checks/dsh_seat.py EXE"""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'checks'))
from s4_web import trial
from s4b_web import request

ACTOR = 40089
HELLO = dict(protocol=1, surface='deepseek-harness.local', capability='observe')
SUMMARY = dict(area='summary', body=HELLO)


def idle(p):
    state = p.status()
    assert state['mode'] == 'pilot' and state['pid'] == p.p.pid and p.port != 17836
    gate = state['team']['gateway']['codex']
    assert not state['busy'] and state['executor_seat']['state'] == 'free'
    assert not gate['enabled'] and gate['used'] == 0 and gate['pending'] is None
    assert not any((p.path / 'runs').iterdir())
    assert all(j['attempt'] == j['run'] == 0 for j in state['items'])
    return state


def bridge(node, p, expected, *, seat=None):
    # 只给一次性子进程本次试验的岗位凭据，不继承主控、代理、模型或用户配置。
    env = {k: os.environ[k] for k in ('SYSTEMROOT', 'WINDIR') if k in os.environ}
    env.update(KM_DSH_PORT=str(p.port), KM_DSH_SEAT=seat or p.seats[ACTOR])
    run = subprocess.run([node, 'ops/deepseek/check.mjs'], cwd=ROOT, env=env,
                         stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
    for key in (env['KM_DSH_SEAT'], p.seats[ACTOR], p.access, p.token):
        assert key.encode() not in run.stdout + run.stderr
    assert not run.stderr and len(run.stdout.splitlines()) == 1
    actual = json.loads(run.stdout)
    assert (run.returncode == 0) == expected['ok']
    assert actual == expected and all(type(actual[k]) is type(v) for k, v in expected.items())


def compare(node, p, before):
    # pending 只数本岗待取件，合成待批工单不能计入。
    expected = dict(protocol=1, actor=ACTOR, version=before['team']['version'],
                    paused=before['paused'], pending=0)
    assert p.call('team', SUMMARY, ACTOR) == dict(ok=True, result=expected)
    bridge(node, p, dict(ok=True, **expected))
    after = idle(p)
    for key in ('items', 'history', 'revision', 'paused'):
        assert after[key] == before[key], key
    for key in ('board', 'version', 'gateway', 'inbox'):
        assert after['team'][key] == before['team'][key], key


def restricted(p):
    p.call('status', actor=ACTOR, want=403)
    p.call('seat', dict(op='issue', actor=ACTOR), ACTOR, 403)
    for cmd in (
        dict(area='filter', body=dict(schema=1, kind='job')),
        dict(area='summary', body=dict(HELLO, op='inbox_take')),
        dict(area='summary', body=dict(HELLO, capability='send_existing')),
    ):
        denied = p.call('team', cmd, ACTOR, 409)
        assert denied['ok'] is False and 'result' not in denied
    # 验明是只读岗位拦截，避免将“查无此件”等业务错误算成权限验证通过。
    for cmd in (
        dict(area='view'),
        request(p, 'inbox', 'inbox_take', id=1),
        request(p, 'board', 'move', id=1, version=1, column='hold'),
    ):
        denied = p.call('team', cmd, ACTOR, 409)
        assert denied['ok'] is False and 'result' not in denied
        assert denied['error'] == '该凭据仅限收件计数'


def check(node, p):
    assert not idle(p)['items']
    p.action('new', title='Synthetic DSH ticket', detail='Private fixture for summary checks')
    initial = idle(p)
    job, = initial['items']
    assert not initial['paused'] and job['id'] == 1 and job['state'] == 'queued'
    active, = [r for r in initial['team']['command_center']['requests'] if r['active']]
    assert active['job'] == job['id'] and active['approval'] == 'approval'

    def grant():
        p.seats[ACTOR] = p.call('seat', dict(op='observe', actor=ACTOR))['seat']

    def revoke():
        p.call('seat', dict(op='revoke', actor=ACTOR))

    unauthorized = dict(ok=False, error='unauthorized')
    grant()
    try:
        compare(node, p, initial)
        restricted(p)
        compare(node, p, initial)
        p.action('pause')
        paused = idle(p)
        assert paused['paused'] and paused['team']['version'] > initial['team']['version']
        compare(node, p, paused)
        previous = p.seats[ACTOR]
        grant()
        assert previous != p.seats[ACTOR]
        bridge(node, p, unauthorized, seat=previous)
        compare(node, p, paused)
    finally:
        revoke()
    p.call('team', SUMMARY, ACTOR, 403)
    bridge(node, p, unauthorized)
    assert idle(p)['items'] == initial['items']
    p.kill()
    bridge(node, p, dict(ok=False, error='unavailable'))
    print('PASS 40089 HTTP/Node summary, pause, write denial, rotation, revocation, offline, zero runs')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    exe = parser.parse_args().exe.resolve(strict=True)
    node = shutil.which('node')
    if not __debug__ or not node:
        raise SystemExit('需要启用 Python 断言并安装 Node.js')
    print('host', sha256(exe.read_bytes()).hexdigest(), flush=True)
    with trial(exe) as pilot:
        check(node, pilot)
