"""用两个宿主程序在全新 pilot 演练冷切换和当前水位恢复。队列与执行器失败分开演练。"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4b_web import budget
from verify_snapshot import verify


# 首次支持相应账本格式的版本。后续版本仍须实际重开同一份试验库。
RESOURCE_READER = (5, 25)
ROSTER_READER = (5, 30)


def release(version):
    major, minor, _ = version.split('.', 2)
    return int(major), int(minor)


def offline(p, exe):
    assert p.p.poll() is not None and p.path == p.work / 'pilot'
    result = subprocess.run([exe, 'status', p.path], capture_output=True, check=True, timeout=15)
    return json.loads(result.stdout)


def check_live(p, digest, upgraded, jobs, head):
    state = p.status()
    assert state['mode'] == 'pilot' and state['pid'] == p.p.pid
    assert state['build'] == digest[:12] and state['project'] == 'workflow-35'
    assert state['paused'] and not state['busy'] and not state['issue']
    assert state['items'] == jobs
    assert state['last_backup'] == (f'snapshot-{head}' if head else None)
    gate = state['team']['gateway']['codex']
    assert not gate['enabled'] and gate['pending'] is None and gate['used'] == 0
    assert not any((p.path / 'runs').iterdir())
    if upgraded or 'executor_seat' in state:
        assert state['executor_seat']['state'] == 'free'
        assert state['executor_seat']['occupied'] == 0
    return state['version']


def stop(p, jobs, version, previous):
    p.action('stop')
    assert p.p.wait(15) == 0
    status = offline(p, p.exe)
    assert status['paused'] and status['tasks'] == len(jobs) and status['build'] == version
    head = status['head']
    assert head > previous
    snapshot = verify(p.path, head, offline_tip=True)
    assert snapshot['paused'] and not snapshot['pending']
    data = json.dumps(jobs, sort_keys=True, separators=(',', ':'), ensure_ascii=False)
    assert snapshot['items_sha256'] == sha256(data.encode()).hexdigest()
    print(version, f'snapshot-{head}', 'paused, queued', len(jobs))
    return head


def drill(steps, digests, new, restore=False):
    jobs, head = [], 0
    with trial(steps[0]) as p:
        p.action('pause')
        for index, exe in enumerate(steps):
            if index:
                # 换程序，原库不动。仅在独立恢复演练中还原刚核实的最新快照。
                if restore:
                    subprocess.run([exe, 'restore', p.path, str(head)], check=True, timeout=15)
                status = offline(p, exe)
                assert status['head'] == head and status['paused'] and status['tasks'] == len(jobs)
                p.exe = exe
                p.start()
            version = check_live(p, digests[exe], exe == new, jobs, head)
            if not index:
                first_version = version
            # status 同样要开写锁，避免把 HTTP 端口冲突误判为单写保护。
            other = steps[(index + 1) % len(steps)]
            probe = subprocess.run([other, 'status', p.path], capture_output=True, timeout=15)
            assert probe.returncode != 0 and b'Busy' in probe.stderr
            title = f'pilot-{index + 1}'
            p.action('new', title=title, detail='cold switch')
            job = p.status()['items'][-1]
            assert job['id'] == index + 1 and job['title'] == title and job['detail'] == 'cold switch'
            assert job['state'] == 'queued' and job['attempt'] == job['run'] == 0
            jobs.append(job)
            check_live(p, digests[exe], exe == new, jobs, head)
            head = stop(p, jobs, version, head)
    return first_version


def refuse_downgrade(p, old, reason):
    before = offline(p, p.exe)
    active = p.path / 'ledger' / 'active'
    witness = active.read_bytes()
    for op in ('status', 'serve'):
        probe = subprocess.run([old, op, p.path], cwd=p.work, capture_output=True, timeout=15)
        assert probe.returncode != 0 and b'InvalidData' in probe.stderr and b'Busy' not in probe.stderr, (op, reason)
        assert active.read_bytes() == witness, 'downgrade probe changed generation or head'
        assert offline(p, p.exe) == before, 'downgrade probe changed the current tip'


def settled_failure(old, new, old_version):
    # Pilot binds the workflow binary itself. It rejects "exec" locally.
    with trial(new) as p:
        p.action('new', title='synthetic', detail='failure')
        budget(p, 1)
        end = time.monotonic() + 20
        while True:
            state = p.status()
            job = state['items'][0]
            if job['state'] == 'blocked':
                break
            if time.monotonic() >= end:
                raise TimeoutError('pilot did not settle')
            time.sleep(.2)
        assert job['attempt'] == 1 and job['run'] > 0
        assert state['executor_seat']['state'] == 'free' and state['executor_seat']['fence'] == 1
        gate = state['team']['gateway']['codex']
        assert gate['failures'] == 1 and not gate['enabled'] and gate['pending'] is None
        version = state['version']
        private_plans = state['team'].get('resource_center', {}).get('schema') == 1
        if release(version) >= RESOURCE_READER:
            assert private_plans
        # 此例只写入私有资源计划，没有岗位失权或改序记录。
        protected = private_plans and release(old_version) < RESOURCE_READER
        p.action('pause')
        for exe in (old, new):
            assert p.action('stop')['action'] == 'stop' and p.p.wait(15) == 0
            if protected and exe == old:
                refuse_downgrade(p, old, 'old host accepted private plans')
                exe = new
            assert offline(p, exe)['build'] == (old_version if exe == old else version)
            p.exe = exe
            p.start()
            state = p.status()
            assert state['version'] == (old_version if exe == old else version)
            assert state['paused'] and not state['busy'] and not state['issue']
            assert state['items'] == [job] and len(list((p.path / 'runs').iterdir())) == 1
        assert state['executor_seat']['state'] == 'free' and state['executor_seat']['fence'] == 1
        assert p.action('stop')['action'] == 'stop' and p.p.wait(15) == 0
        print('Failure settled once. Free seat and ticket history survived', 'refused downgrade' if protected else 'rollback')
        return version


def lost_role_downgrade(old, new, digests, old_version):
    # 未发生失权前可回读。产生失权记录后，新旧读者按是否支持该记录分别验证。
    with trial(new) as p:
        p.action('pause')
        digest = digests[new]
        version = check_live(p, digest, True, [], 0)
        for role in (2, 3, 4):
            p.team(1, 'inbox_role', role=role, groups=[], active=True)
        p.team(1, 'decision_open', question='pilot', candidate='original', options=['A'],
               voters=[2], required=[2], threshold=1, blind=3, operator=4,
               deadline=int(time.time()) + 3600, budget=1, depth=1)

        def original():
            view = p.view(1)
            assert any(r['role'] == 3 and r['active'] for r in view['inbox']['roles'])
            row, = view['decisions']['decisions']
            assert (row['id'], row['revision'], row['accepted']) == (1, 1, None)
            return row

        pending = original()
        assert pending['gate'] == 'pending' and not pending.get('lost_roles')
        head = stop(p, [], version, 0)
        readable = offline(p, old)
        assert readable['build'] == old_version and readable['head'] == head
        p.start()
        assert check_live(p, digest, True, [], head) == version and original() == pending
        p.team(1, 'inbox_role', role=3, groups=[], active=False)
        p.team(1, 'inbox_role', role=3, groups=[], active=True)
        returned = original()
        assert returned['lost_roles'] == [3] and returned['gate'] == 'returned'
        head = stop(p, [], version, head)
        if release(old_version) < ROSTER_READER:
            refuse_downgrade(p, old, 'old reader accepted a decision with a lost role')
            outcome = 'refused'
        else:
            p.exe = old
            p.start()
            assert check_live(p, digests[old], True, [], head) == old_version and original() == returned
            head = stop(p, [], old_version, head)
            p.exe = new
            outcome = 'preserved'
        p.start()
        assert check_live(p, digest, True, [], head) == version and original() == returned
        stop(p, [], version, head)
        print(old_version, outcome, 'after role loss. Original returned and unsigned.')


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
    old_version = drill((old, new, old, new), digests, new)
    new_version = settled_failure(old, new, old_version)
    if release(old_version) >= RESOURCE_READER and release(new_version) >= ROSTER_READER:
        lost_role_downgrade(old, new, digests, old_version)
    drill((new, new), digests, new, restore=True)
    print('Cold rollout, rollback, re-upgrade and current-tip restore passed')
