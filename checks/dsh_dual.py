"""隔离双端 HTTP 回归。python checks/dsh_dual.py <workflow.exe>，仅需本地 rustc。

DeepSeek 使用宿主的 pilot 回件。Codex 使用临时编译的 checks/s7_fixture.rs。
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from uuid import UUID

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, trial, wait_for
from s76 import center, post
from s76_permits import refuse


def authorize(p):
    p.action('new', title='隔离双端', detail='S7-A1')
    p.action('new', title='不在范围内', detail='- S7-A2\n- S7-B1')
    first, other = [r for r in center(p)['requests'] if r['active'] and r['kind'] == 'dispatch']
    assert first['affected'] == [1] and other['affected'] == [2, 3]
    route = dict(job=1, maker='deepseek-harness', review='codex', model='deepseek-v4-pro',
                 paid_calls=1, max_tokens=2048, runtime_sha256='a' * 64, disconnect_after_save=True)
    until = int(time.time()) + 600
    answer = dict(key=first['key'], choice='approve', reason='仅试验单', limit=3, until=until,
                  route=route)
    activation = dict(keys=[first['key']], evidence='仅试验夹具', limit=3, until=until - 30)
    grant = dict(activation, route=route)
    refuse(p, 'activate', **grant)
    for change in (dict(job=2), dict(maker='codex'), dict(review='deepseek-harness'),
                   dict(model='wrong'), dict(paid_calls=2), dict(max_tokens=2049),
                   dict(runtime_sha256='x' * 64)):
        refuse(p, 'ballot', answers=[dict(answer, route=dict(route, **change))])
    for change in (dict(limit=2), dict(limit=4), dict(until=until + 3600),
                   dict(key=other['key'], route=dict(route, job=2))):
        refuse(p, 'ballot', answers=[dict(answer, **change)])
    refuse(p, 'ballot', answers=[answer, dict(key=other['key'], choice='defer', reason='等待')])
    assert not center(p)['answers']
    assert post(p, 'ballot', answers=[answer]) == dict(answers=[1], activated=False)
    saved, = center(p)['answers']
    assert saved['route'] == route and saved['limit'] == 3
    refuse(p, 'activate', **activation)  # 不得退化为普通 Codex 额度。
    for change in (dict(limit=2), dict(limit=4), dict(until=until + 1),
                   dict(keys=[first['key'], other['key']]), dict(route=dict(route, job=2)),
                   dict(route=dict(route, runtime_sha256='b' * 64)),
                   dict(route=dict(route, disconnect_after_save=False))):
        refuse(p, 'activate', **dict(grant, **change))
    assert not center(p)['permits'] and not native(p.status())['used']
    assert not calls(p) and not any((p.path / 'runs').iterdir())
    cmd = request(p, 'command_center', 'activate', **grant)
    p.call('team', cmd)
    return cmd


def verify_runs(p, state, grant):
    job = state['items'][0]
    assert job['attempt'] == 1 and job['candidate'] == 'candidate-S7-A1'
    assert job['review'] == 'PASS\nverified-S7-A1' and job['author'] != job['reviewer']
    budget = native(state)
    assert budget['route'] == grant['route'] and budget['groups'] == [1]
    assert (budget['used'], budget['deepseek_used'], budget['codex_used']) == (3, 1, 2)
    assert budget['remaining'] == budget['retry_left'] == 0 and not budget['enabled']
    assert budget['pending'] is None and state['executor_seat']['state'] == 'free'
    cc = state['team']['command_center']
    permit, = cc['permits']
    assert permit['route'] == grant['route'] and permit['answers'] == [1]
    assert permit['groups'] == [1] and permit['limit'] == 3 and permit['until'] == grant['until']
    assert cc['audit']['ok']
    ops = cc['audit']['operations']
    phases = ('work', 'check', 'review')
    assert [(o['phase'], o['event']) for o in ops] == [
        (phase, event) for phase in phases for event in ('reserved', 'launched', 'receipt')]
    assert all(o['job'] == o['group'] == o['attempt'] == 1 and o['permit'] == permit['id']
               for o in ops)
    runs = [o['run'] for o in ops[::3]]
    root = p.path / 'runs'
    assert len(set(runs)) == 3 and {int(d.name) for d in root.iterdir()} == set(runs)
    assert calls(p) == [(runs[1], 'check', job['reviewer']), (runs[2], 'review', job['reviewer'])]
    assert job['run'] == runs[2]
    for index, run in enumerate(runs):
        steps = ops[index * 3:index * 3 + 3]
        assert all(o['run'] == run for o in steps)
        reserved, launched, receipt = (o['facts'] for o in steps)
        assert reserved['executor'] == ('deepseek-harness' if index == 0 else 'codex')
        expected_model = 'deepseek-v4-pro' if index == 0 else 'gpt-6.3-astra'
        assert reserved['role_policy'] == 2 and reserved['selection']['model'] == expected_model
        assert (reserved['used'], reserved['remaining']) == (index + 1, 2 - index)
        assert launched['wrapper'] and receipt['valid']
        assert receipt['next_state'] == ('acceptance' if index == 2 else 'queued')
        path = root / str(run)
        raw = (path / 'input.json').read_bytes()
        req = json.loads(raw)
        assert req['selection'] == reserved['selection']
        assert sha256(raw).hexdigest() == reserved['input_sha256'] == receipt['input_sha256']
        raw = (path / 'result.json').read_bytes()
        result = json.loads(raw)
        assert sha256(raw).hexdigest() == receipt['result_sha256']
        assert req['run'] == result['run'] == run and not result['fault']
        if index == 0:
            ticket = req['maker']
            handoff = json.loads((path / 'handoff.json').read_bytes())
            assert ticket['route'] == grant['route'] and ticket['until'] == grant['until']
            assert ticket['run'] == handoff['run'] == run and not req['resume']
            assert ticket['operation'] == handoff['operation'] == UUID(job['author']).hex
            assert result['thread'] == job['author'] and result['text'] == handoff['text'] == job['candidate']
            assert receipt['reconnected'] is True and receipt['provider']['disconnected'] is True
            usage = receipt['provider']
            assert usage['model'] == grant['route']['model']
            assert usage['request_sha256'] == handoff['request_sha256'] == sha256(b'pilot').hexdigest()
            assert usage['prompt_sha256'] == handoff['input_sha256'] == sha256(req['prompt'].encode()).hexdigest()
            digest = sha256(job['candidate'].encode()).hexdigest()
            assert (path / 'reconnected').read_text('ascii') == handoff['text_sha256'] == receipt['digest'] == digest
        else:
            assert receipt['meter']['reported_model'] == expected_model
            assert not req.get('maker') and not (path / 'handoff.json').exists()
            assert not (path / 'reconnected').exists() and not receipt.get('provider')
            assert result['thread'] == job['reviewer']
            if index == 1:
                assert not req['resume'] and 'S7-A1' not in req['prompt'] and result['text'] == 'CLEAN'
            else:
                assert req['resume'] == job['reviewer'] and job['candidate'] in req['prompt']
                assert result['text'] == job['review']


def exercise(p):
    cmd = authorize(p)
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '双端原单独验')
    grant = {k: v for k, v in cmd['body'].items() if k != 'op'}
    verify_runs(p, state, grant)
    assert p.call('team', cmd)['result'] == {'replay': True}
    refuse(p, 'activate', **grant)
    job = state['items'][0]
    p.action('accept', id=1, attempt=1, run=job['run'])
    before = p.status()
    time.sleep(1.2)
    after = p.status()
    assert after['revision'] == before['revision'] and not after['issue'] and not after['busy']
    assert after['items'][0]['state'] == 'done'
    assert all(j['state'] == 'queued' and j['run'] == j['attempt'] == 0 for j in after['items'][1:])
    assert native(after)['used'] == 3 and native(after)['remaining'] == 0
    assert len(calls(p)) == 2 and len(list((p.path / 'runs').iterdir())) == 3
    assert [o['event'] for o in center(p)['audit']['operations'][9:]] == ['accepted']
    p.action('stop')
    assert p.p.wait(15) == 0
    print('DSH pilot: original handoff recovered once, synthetic Codex check + review, 3/3, no replay')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    exe = cli.parse_args().exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix='workflow-dual-fixture-') as tmp:
        fixture = Path(tmp) / 's7_fixture.exe'
        source = Path(__file__).resolve().with_name('s7_fixture.rs')
        subprocess.run(['rustc', '--edition', '2021', source, '-o', fixture], cwd=tmp, check=True)
        assert MARKER.encode('ascii') in fixture.read_bytes()
        digest = sha256(exe.read_bytes()).hexdigest()
        print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
        trial(exe, fixture, digest, exercise)
