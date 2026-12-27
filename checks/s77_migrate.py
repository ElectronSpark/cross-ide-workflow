"""S7.7j. Cold migration of two fresh pilots, never a supplied data directory.

python -I -B -X utf8 checks/s77_migrate.py OLD_5_20_EXE NEW_5_25_EXE S7_FIXTURE_EXE
"""
import argparse
from functools import partial
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import MARKER, calls, check_runs, native, quiet, scoped_budget, trial, wait_for
from s77 import grant, model, need, pool, requires, send
from s77_wake import _accept, _queued


OLD = '5.20.0'
NEW = '5.29.0'


def _stop(p):
    assert p.action('stop')['action'] == 'stop'
    assert p.p.wait(15) == 0


def _offline(p, exe, op='status'):
    # No status probe or replacement host may share a writer with the pilot.
    assert p.p.poll() is not None and p.path == p.work / 'pilot'
    return subprocess.run([exe, op, p.path], cwd=p.work, timeout=12, capture_output=True)


def _tip(p, exe, version):
    result = _offline(p, exe)
    assert result.returncode == 0
    state = json.loads(result.stdout)
    assert state['build'] == version and state['paused'] and state['tasks'] == 2
    return state['head']


def _upgrade(p, new, digest, previous):
    assert p.p.poll() is not None
    p.exe = new
    p.start()
    state = p.status()
    assert (state['mode'], state['pid'], state['version']) == ('pilot', p.p.pid, NEW)
    assert state['build'] == digest[:12] and state['root'] == previous['root']
    assert state['team']['gateway']['epoch'] != previous['team']['gateway']['epoch']
    assert not native(state)['enabled'] and not native(state)['same_epoch']
    assert all(not row['valid'] for row in state['team']['resource_center']['grants'])
    return state


def _old_jobs(p, count):
    assert p.status()['version'] == OLD
    send(p, 'register', **pool('build'))
    for job in range(1, count + 1):
        p.action('new', title=f'Original target {job}', detail=f'S7-A{job}')
        requires(p, job, need('build'))
    grant(p, 'build', list(range(1, count + 1)))
    return scoped_budget(p, 6, groups=[1])


def _preserved(old, current):
    # New versions may expose additional fields such as the release reason.
    for key, value in old.items():
        assert current[key] == value, key


def migration(p, new, digest):
    old = p.exe
    (p.work / 'release-first').touch()
    permit = _old_jobs(p, 2)
    ready = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '旧版首单交回')
    check_runs(p, ready, 1)
    _accept(p, ready['items'][0])
    p.action('pause')
    before = quiet(p, 3)
    records = calls(p)
    assert before['items'][0]['state'] == 'done'
    _queued(before['items'][1])
    assert native(before)['remaining'] == 3 and native(before)['same_epoch']
    prior = before['team']['resource_center']
    released, = prior['leases']
    assert released['state'] == 'released' and released['run'] == records[0][0]
    assert prior['grants'][0]['valid'] and prior['pools'][0]['held'] == 0
    _stop(p)
    old_head = _tip(p, old, OLD)

    upgraded = _upgrade(p, new, digest, before)
    assert upgraded['paused'] and not upgraded['issue'] and upgraded['items'] == before['items']
    assert upgraded['executor_seat'] == before['executor_seat']
    assert upgraded['last_backup'] == f'snapshot-{old_head}'
    center = upgraded['team']['resource_center']
    assert len(center['pools']) == len(prior['pools']) == 1
    _preserved(prior['pools'][0], center['pools'][0])
    assert center['events'][:len(prior['events'])] == prior['events']
    assert center['dependencies']['history'] == prior['dependencies']['history']
    assert center['dependencies']['reverse']['build'][0]['status'] == 'permission'
    _preserved(released, center['leases'][0])
    assert p.call('team', permit)['result'] == {'replay': True}
    assert native(p.status()) == native(upgraded)

    # Commit through the new resource path. A 5.20 reader must now reject the
    # minimum-reader format before it can serve, rather than ignore new rules.
    send(p, 'register', **pool('new-pool', 2))
    written = p.status()
    assert [r['name'] for r in model(p)['pools']] == ['build', 'new-pool']
    _stop(p)
    head = _tip(p, new, NEW)
    assert head > old_head
    for op in ('status', 'serve'):
        result = _offline(p, old, op)
        assert result.returncode != 0 and b'InvalidData' in result.stderr, op
        assert b'Busy' not in result.stderr and _tip(p, new, NEW) == head
        assert calls(p) == records

    current = _upgrade(p, new, digest, written)
    assert current['paused'] and current['items'] == before['items']
    assert current['team']['resource_center']['pools'] == written['team']['resource_center']['pools']
    assert current['last_backup'] == f'snapshot-{head}'
    p.action('resume')
    assert not native(p.status())['enabled']
    scoped_budget(p, 3, groups=[2])
    waiting = quiet(p, 3)
    assert waiting['scheduler']['state'] == 'resource' and waiting['scheduler']['item'] == 2
    assert calls(p) == records
    replacement = grant(p, 'build', [2])
    delivered = wait_for(p, lambda s: s['items'][1]['state'] == 'acceptance', '原第二组交回')
    _accept(p, delivered['items'][1])
    final = quiet(p, 6)
    check_runs(p, final, 2)
    assert calls(p)[:3] == records and final['items'][0] == before['items'][0]
    assert [(j['id'], j['group'], j['state']) for j in final['items']] == [(1, 1, 'done'), (2, 2, 'done')]
    assert native(final)['remaining'] == 0 and final['scheduler']['state'] == 'idle'
    first, second = final['team']['resource_center']['leases']
    _preserved(released, first)
    assert second['job'] == 2 and second['grant'] == replacement['id']
    assert second['run'] == calls(p)[3][0] and second['state'] == 'released'
    assert second['fence'] > first['fence']
    _stop(p)
    print(f'J: original jobs 1/2 retained, heads {old_head}->{head}, old status/serve refused, 6 calls')


def in_flight(p, new, digest):
    permit = _old_jobs(p, 1)
    active = wait_for(p, lambda s: s['busy'] and bool(calls(p)), '旧代制作实领')
    run = active['items'][0]['run']
    first, = calls(p)
    path = p.path / 'runs' / str(run)
    assert first[:2] == (run, 'work') and (path / 'started').is_file()
    assert active['pid'] == p.p.pid and active['mode'] == 'pilot'
    assert native(active)['pending'] == run and active['executor_seat']['state'] == 'held'
    lease, = active['team']['resource_center']['leases']
    assert lease['state'] == 'held' and lease['run'] == run

    # Only kill this trial's host. The old worker completes its original request.
    p.kill()
    (p.work / 'release-first').touch()
    receipt = path / 'result.json'
    deadline = time.monotonic() + 20
    while not receipt.is_file():
        if time.monotonic() >= deadline:
            raise TimeoutError('旧代执行器未交回原件')
        time.sleep(.08)
    original = json.loads(receipt.read_text(encoding='utf8'))
    assert original['run'] == run and original['thread'] == first[2] and not original['fault']
    assert original['text'] == 'candidate-S7-A1'
    _upgrade(p, new, digest, active)
    deadline = time.monotonic() + 10
    while True:
        state = p.status()
        assert not state['issue'] and calls(p) == [first]
        job, = state['items']
        assert job['id'] == job['attempt'] == 1 and job['run'] == run
        if job['state'] == 'uncertain':
            break
        if time.monotonic() >= deadline:
            raise TimeoutError('旧代原件未转入待核')
        time.sleep(.08)
    assert state['executor_seat']['state'] == 'uncertain' and state['executor_seat']['run'] == run
    assert native(state)['pending'] == run and native(state)['used'] == 1
    center = state['team']['resource_center']
    _preserved(lease, center['leases'][0])
    assert center['pools'][0]['held'] == 1 and center['recovery'][0]['decision'] == 'reconcile'
    assert p.call('team', permit)['result'] == {'replay': True}
    scoped_budget(p, 3, groups=[1], want=409)
    p.action('pause')
    p.action('recover', id=1, attempt=1, run=run, reason='isolated matching original receipt')
    recovered = quiet(p, 1)
    job, = recovered['items']
    assert job['phase'] == 'check' and job['candidate'] == original['text'] and job['author'] == first[2]
    settled, = recovered['team']['resource_center']['leases']
    assert settled['run'] == run and settled['fence'] == lease['fence'] and settled['state'] == 'released'
    p.action('resume')
    assert not native(p.status())['enabled'] and calls(p) == [first]
    scoped_budget(p, 2, groups=[1])
    final = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '新代仅续自检与独验')
    check_runs(p, final, 1)
    assert calls(p)[0] == first and native(final)['remaining'] == 0
    _accept(p, final['items'][0])
    assert p.status()['items'][0]['state'] == 'done'
    _stop(p)
    print(f'J: old run {run} held across interruption, reconciled once, only check and review followed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('old_exe', 'new_exe', 'fixture'):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    old, new, fixture = (v.resolve(strict=True) for v in (args.old_exe, args.new_exe, args.fixture))
    if not __debug__ or len({old, new, fixture}) != 3 or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Requires distinct hosts, checks/s7_fixture.rs and assertions')
    digests = [sha256(exe.read_bytes()).hexdigest() for exe in (old, new, fixture)]
    assert len(set(digests)) == 3
    print('old', digests[0], 'new', digests[1], 'fixture', digests[2])
    for scenario in (migration, in_flight):
        trial(old, fixture, digests[0], partial(scenario, new=new, digest=digests[1]))
