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


def offline(p, exe):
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



def settled_failure(old, new):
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
        protected=state['team'].get('resource_center',{}).get('schema')==1
        p.action('pause')
        for exe in (old, new):
            assert p.action('stop')['action'] == 'stop' and p.p.wait(15) == 0
            if protected and exe==old:
                probe=subprocess.run([old,'status',p.path],capture_output=True,timeout=15)
                assert probe.returncode!=0 and b'Busy' not in probe.stderr, 'old host accepted private plans'
                exe=new
            p.exe = exe
            p.start()
            state = p.status()
            assert state['paused'] and not state['busy'] and not state['issue']
            assert state['items'] == [job] and len(list((p.path / 'runs').iterdir())) == 1
        assert state['executor_seat']['state'] == 'free' and state['executor_seat']['fence'] == 1
        assert p.action('stop')['action'] == 'stop' and p.p.wait(15) == 0
        print('Failure settled once. Free seat and ticket history survived', 'refused downgrade' if protected else 'rollback')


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
    settled_failure(old, new)
    drill((old, new, old, new), digests, new)
    drill((new, new), digests, new, restore=True)
    print('Cold rollout, rollback, re-upgrade and current-tip restore passed')
