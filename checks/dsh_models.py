"""自动选模 HTTP 回归。python -I -B -X utf8 checks/dsh_models.py <workflow.exe>

每例使用全新的 pilot 库。DeepSeek 由宿主模拟，Codex 仅运行本地 rustc 编译的假执行器。
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, scoped_budget, trial, wait_for
from s76 import center, post
from s76_permits import refuse
from s79_sprint import send_scope, sprint, start, step


SOL, ASTRA = 'gpt-6.2-sol', 'gpt-6.3-astra'
LAYER = dict(prefer='auto', codex_model=SOL, effort='low')
ROUTE = dict(job=1, maker='deepseek-harness', review='codex', model='deepseek-v4-pro',
             paid_calls=1, max_tokens=2048, runtime_sha256='a' * 64, disconnect_after_save=False)
REVISION = 'fixture revision'


def setup(p, *, revision=False, fingerprint='a'):
    (p.work / 'release-first').touch()
    p.action('new', title='隔离自动选模', detail='S7-A1')
    assert p.status()['team']['resource_center']['models']['version'] == 0
    layer = dict(level='job', id=1, layer=LAYER, reason='evidence', version=0)
    p.call('team', request(p, 'resource_center', 'model_layer', **layer))
    assert p.status()['team']['resource_center']['models']['version'] == 1
    row, = [r for r in center(p)['requests'] if r['active'] and r['kind'] == 'dispatch']
    assert row['affected'] == [1]
    models = dict(job=1, version=1, complexity='simple', paid_calls=1, allow_failover=True,
                  allow_revision=revision, runtime_sha256=fingerprint * 64)
    limit = 6 if revision else 3
    until = int(time.time()) + 600
    answer = dict(key=row['key'], choice='approve', reason='仅试验夹具', limit=limit,
                  until=until, models=models)
    grant = dict(keys=[row['key']], evidence='仅试验夹具', limit=limit,
                 until=until - 30, models=models)
    return answer, grant


def approve(p, answer):
    assert post(p, 'ballot', answers=[answer]) == dict(answers=[1], activated=False)
    saved, = center(p)['answers']
    assert saved['models'] == answer['models'] and saved['limit'] == answer['limit']
    assert saved['role_policy'] == 2
    bindings = saved['model_binding']['role_bindings']
    assert bindings['check']['model'] == bindings['review']['model'] == ASTRA
    assert not center(p)['permits'] and not native(p.status())['used']
    assert not calls(p) and not any((p.path / 'runs').iterdir())


def stale(p):
    answer, grant = setup(p)
    change = dict(level='project', id=0, layer=dict(effort='medium'), reason='evidence')
    # 外层协作版本始终取最新值，只让模型策略的版本过时。
    p.call('team', request(p, 'resource_center', 'model_layer', version=0, **change), want=409)
    assert p.status()['team']['resource_center']['models']['version'] == 1
    refuse(p, 'ballot', answers=[dict(answer, models=dict(answer['models'], version=0))])
    approve(p, answer)
    p.call('team', request(p, 'resource_center', 'model_layer', version=1, **change))
    assert p.status()['team']['resource_center']['models']['version'] == 2
    refuse(p, 'activate', **grant)
    refuse(p, 'activate', **dict(grant, models=dict(grant['models'], version=2)))
    assert not center(p)['permits'] and not center(p)['audit']['operations']
    assert not native(p.status())['used'] and not calls(p) and not any((p.path / 'runs').iterdir())


def verify(p, grant, attempt, *, fallback=False):
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance'
                     and s['items'][0]['attempt'] == attempt, f'第 {attempt} 轮独验')
    job, = state['items']
    assert job['candidate'] == 'candidate-S7-A1' and job['review'] == 'PASS\nverified-S7-A1'
    versions = job['prior'] + [job]
    assert [v['attempt'] for v in versions] == list(range(1, attempt + 1))
    assert len({v[k] for v in versions for k in ('author', 'reviewer')}) == 2 * attempt
    used, paid = 3 * attempt, 0 if fallback else grant['models']['paid_calls']
    gate = native(state)
    assert (gate['used'], gate['deepseek_used'], gate['codex_used']) == (used, paid, used - paid)
    assert gate['remaining'] == grant['limit'] - used and gate['pending'] is None
    assert state['executor_seat']['state'] == 'free'
    cc = state['team']['command_center']
    permit, = cc['permits']
    assert permit['models'] == grant['models'] and permit['groups'] == [1]
    assert permit['answers'] == [1] and len(cc['answers']) == 1 and permit['limit'] == grant['limit']
    assert cc['audit']['ok']
    ops = cc['audit']['operations']
    assert [(o['attempt'], o['phase'], o['event']) for o in ops] == [
        (n, phase, event) for n in range(1, attempt + 1) for phase in ('work', 'check', 'review')
        for event in ('reserved', 'launched', 'receipt')]
    assert all(o['job'] == o['group'] == 1 and o['permit'] == permit['id'] for o in ops)
    runs = [o['run'] for o in ops[::3]]
    root = p.path / 'runs'
    assert len(set(runs)) == used and set(runs) == {int(d.name) for d in root.iterdir()}
    assert job['run'] == runs[-1]
    expected_calls = []
    for i, run in enumerate(runs):
        rows = ops[3 * i:3 * i + 3]
        assert all(o['run'] == run for o in rows)
        reserved, launched, receipt = (o['facts'] for o in rows)
        phase, version = rows[0]['phase'], versions[i // 3]
        assert (reserved['used'], reserved['remaining']) == (i + 1, grant['limit'] - i - 1)
        assert launched['wrapper'] and receipt['valid']
        assert receipt['next_state'] == ('acceptance' if phase == 'review' else 'queued')
        pick = reserved['selection']
        assert reserved['role_policy'] == 2
        assert pick['executor'] == reserved['executor'] and pick['reason'].strip()
        assert pick['fallback'] is (fallback and i == 0) and pick['tier'] == 'standard'
        path = root / str(run)
        raw = (path / 'input.json').read_bytes()
        req = json.loads(raw)
        assert sha256(raw).hexdigest() == reserved['input_sha256'] == receipt['input_sha256']
        raw = (path / 'result.json').read_bytes()
        result = json.loads(raw)
        assert sha256(raw).hexdigest() == receipt['result_sha256']
        assert req['run'] == result['run'] == run and not result['fault']
        thread = version['author'] if phase == 'work' else version['reviewer']
        assert result['thread'] == thread
        if i < paid:
            assert pick['executor'] == 'deepseek-harness' and pick['effort'] == 'off'
            assert pick['model'] == receipt['provider']['model'] == 'deepseek-v4-pro'
            assert receipt['provider']['request_sha256'] == sha256(b'pilot').hexdigest()
            assert req['maker']['run'] == run and (path / 'handoff.json').is_file()
        else:
            work_model = ASTRA if grant['models']['complexity'] == 'complex' else SOL
            expected_model = work_model if phase == 'work' else ASTRA
            assert pick['executor'] == 'codex' and pick['model'] == expected_model
            assert req['selection'] == pick and receipt['meter']['reported_model'] == expected_model
            assert pick['effort'] == LAYER['effort'] and not receipt.get('provider')
            assert not req.get('maker') and not (path / 'handoff.json').exists()
            expected_calls.append((run, phase, thread))
        if phase == 'review':
            assert req['resume'] == thread and version['candidate'] in req['prompt']
            assert result['text'] == version['review']
        else:
            assert not req['resume']
            if phase == 'check':
                assert 'S7-A1' not in req['prompt'] and result['text'] == 'CLEAN'
            elif i == 3:
                assert REVISION in req['prompt'] and versions[0]['candidate'] in req['prompt']
    assert calls(p) == expected_calls
    return job


def revision(p):
    answer, grant = setup(p, revision=True)
    refuse(p, 'activate', **grant)
    refuse(p, 'ballot', answers=[dict(answer, limit=3)])
    for change in (dict(job=2), dict(paid_calls=2), dict(complexity='unknown'),
                   dict(runtime_sha256='x' * 64), dict(model='override')):
        refuse(p, 'ballot', answers=[dict(answer, models=dict(answer['models'], **change))])
    approve(p, answer)
    refuse(p, 'activate', **{k: v for k, v in grant.items() if k != 'models'})
    for change in (dict(complexity='complex'), dict(allow_failover=False), dict(paid_calls=0),
                   dict(allow_revision=False), dict(runtime_sha256='b' * 64)):
        refuse(p, 'activate', **dict(grant, models=dict(grant['models'], **change)))
    cmd = request(p, 'command_center', 'activate', **grant)
    p.call('team', cmd)
    first = verify(p, grant, 1)
    p.action('return', id=1, attempt=1, run=first['run'], reason=REVISION)
    second = verify(p, grant, 2)
    prior, = second['prior']
    assert prior['reason'] == REVISION and first['task'] == second['task']
    assert all(prior[k] == first[k] for k in ('candidate', 'author', 'reviewer', 'review'))
    assert p.call('team', cmd)['result'] == dict(replay=True)
    refuse(p, 'activate', **grant)


def failover(p):
    answer, grant = setup(p, fingerprint='b')
    # 旧双端路由自身有效且也是 3 次，不能与自动选模并存或在启用时偷换。
    refuse(p, 'ballot', answers=[dict(answer, limit=6)])
    refuse(p, 'ballot', answers=[dict(answer, route=ROUTE)])
    approve(p, answer)
    refuse(p, 'activate', **dict(grant, route=ROUTE))
    refuse(p, 'activate', route=ROUTE, **{k: v for k, v in grant.items() if k != 'models'})
    post(p, 'activate', **grant)
    verify(p, grant, 1, fallback=True)


def no_fallback(p):
    answer, grant = setup(p, fingerprint='b')
    answer['models']['allow_failover'] = False
    grant['models']['allow_failover'] = False
    approve(p, answer)
    cmd = request(p, 'command_center', 'activate', **grant)
    p.call('team', cmd)
    s = wait_for(p, lambda st: native(st)['remaining'] == 0, '未授权切换时应停止')
    assert native(s)['pending'] is None and native(s)['used'] == 0
    assert s['items'][0]['attempt'] == 0 and s['items'][0]['state'] == 'queued'
    assert p.call('team', cmd)['result'] == dict(replay=True)
    assert not native(p.status())['remaining'] and not calls(p) and not any((p.path / 'runs').iterdir())


def complex_roles(p):
    answer, grant = setup(p)
    refuse(p, 'ballot', answers=[dict(answer, models=dict(answer['models'], complexity='complex'))])
    p.call('team', request(p, 'resource_center', 'model_layer', level='job', id=1,
                           version=1, layer=dict(LAYER, prefer='deepseek'), reason='evidence'))
    binding = dict(answer['models'], version=2, complexity='complex', paid_calls=0, runtime_sha256='')
    refuse(p, 'ballot', answers=[dict(answer, models=binding)])
    assert not center(p)['answers'] and not native(p.status())['used']
    p.call('team', request(p, 'resource_center', 'model_layer', level='job', id=1,
                           version=2, layer=LAYER, reason='evidence'))
    row, = [r for r in center(p)['requests'] if r['active'] and r['kind'] == 'dispatch']
    answer['key'], grant['keys'] = row['key'], [row['key']]
    binding['version'] = 3
    answer['models'] = grant['models'] = binding
    approve(p, answer)
    post(p, 'activate', **grant)
    verify(p, grant, 1)


def continue_review(p):
    # 旧单制作完成后额度耗尽。新增工程层不应要求删策略或重跑制作。
    (p.work / 'release-first').touch()
    p.action('new', title='既有工单', detail='S7-A1')
    scoped_budget(p, 1, groups=[1])
    state = wait_for(p, lambda s: s['items'][0]['phase'] == 'check', '原制作回件')
    original, = state['items']
    assert native(state)['remaining'] == 0 and original['state'] == 'queued'
    p.call('team', request(p, 'resource_center', 'model_layer', level='project', id=0,
                           version=0, layer=dict(LAYER, tier='fast'), reason='evidence'))
    scoped_budget(p, 2, groups=[1])
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '旧单按标准档续办')
    job, = state['items']
    assert job['attempt'] == 1 and job['review'] == 'PASS\nverified-S7-A1'
    assert all(job[k] == original[k] for k in ('task', 'candidate', 'author'))
    assert job['author'] != job['reviewer']
    cc = state['team']['command_center']
    assert cc['audit']['ok'] and len(cc['permits']) == 2
    work, check, review = [o for o in cc['audit']['operations'] if o['event'] == 'reserved']
    assert work['permit'] == cc['permits'][0]['id'] and work['run'] == original['run']
    assert calls(p) == [(work['run'], 'work', job['author']), (check['run'], 'check', job['reviewer']),
                        (review['run'], 'review', job['reviewer'])]
    for op in (check, review):
        pick = op['facts']['selection']
        assert op['permit'] == cc['permits'][1]['id'] and pick['executor'] == 'codex'
        assert pick['model'] == ASTRA and pick['tier'] == 'standard'
    assert work['facts']['selection']['model'] == SOL
    gate = native(state)
    assert gate['codex_used'] == 3 and gate['deepseek_used'] == gate['remaining'] == 0


def sprint_recheck(p):
    # 原单在积压池内时批准旧双端路由，派发前首次进入禁止付费的 Sprint。
    p.action('new', title='积压池原单', detail='S7-A1')
    p.action('new', title='期内原单', detail='S7-A2')
    send_scope(p, 'classify', jobs=[1], line='backlog', approved=True, reason='hold')
    sid = start(p, [2], target=True)
    p.call('team', request(p, 'resource_center', 'model_layer', level='sprint', id=sid,
                           version=0, layer=dict(allow_deepseek=False), reason='evidence'))
    row, = [r for r in center(p)['requests'] if r['active'] and r['job'] == 1]
    until = int(time.time()) + 600
    answer = dict(key=row['key'], choice='approve', limit=3, until=until, route=ROUTE, reason='pilot')
    post(p, 'ballot', answers=[answer])
    grant = dict(keys=[row['key']], limit=3, until=until - 30, route=ROUTE, evidence='pilot')
    cmd = request(p, 'command_center', 'activate', **grant)
    p.call('team', cmd)
    before = native(p.status())
    assert before['route'] == ROUTE and before['remaining'] == 3 and before['used'] == 0
    step(p, 'amend', sid, add=[1], remove=[])
    state = wait_for(p, lambda s: native(s)['remaining'] == 0, '移入受限 Sprint 后关闭旧许可')
    assert p.call('team', cmd)['result'] == dict(replay=True)
    after = p.status()
    assert native(after) == native(state) and native(after)['pending'] is None
    assert native(after)['used'] == native(after)['deepseek_used'] == 0
    assert sprint(after, sid)['used'] == 0 and after['executor_seat']['state'] == 'free'
    assert all(j['state'] == 'queued' and j['attempt'] == j['run'] == 0 for j in after['items'])
    assert not after['team']['command_center']['audit']['operations']
    assert not calls(p) and not any((p.path / 'runs').iterdir())


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    exe = cli.parse_args().exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix='workflow-models-fixture-') as tmp:
        fixture = Path(tmp) / 's7_fixture.exe'
        source = Path(__file__).resolve().with_name('s7_fixture.rs')
        subprocess.run(['rustc', '--edition', '2021', source, '-o', fixture], cwd=tmp, check=True)
        assert MARKER.encode('ascii') in fixture.read_bytes()
        digest = sha256(exe.read_bytes()).hexdigest()
        print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
        for scenario in (stale, revision, failover, no_fallback, complex_roles, continue_review, sprint_recheck):
            trial(exe, fixture, digest, scenario)
            print('DSH models pilot:', scenario.__name__, 'passed')
