"""Read-only desktop walkthrough and lifecycle checks against independent loopback Pilots.

Run with an absolute path to a dedicated workflow-host test executable. Chrome
and Playwright are required for the browser leg. No production directory is used.
"""
import argparse
from http.client import HTTPConnection
import json
import re
import subprocess
from pathlib import Path
from queue import Queue
from threading import Thread
from uuid import uuid4

import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial


TITLE = '合成工单 · 会话中心原单回查'
OBSERVER = 31


def command(op, **fields):
    return dict(op=op, request=uuid4().hex, **fields)


def register(**fields):
    defaults = dict(role='coordinator', provider='codex', model='demo-model',
                    tier='standard', activity='running')
    return command('register', **(defaults | fields))


def mutate(pilot, handle, op, activity, **fields):
    return pilot.call('agents', command(op, id=handle['id'], version=handle['version'],
                                        activity=activity, **fields))


def snapshot(pilot):
    data = pilot.call('agents')
    assert isinstance(data['at'], int)
    records = {row['id']: row for row in data['rows'] if row['source'] == 'registered'}
    embedded = pilot.status()['agents']
    assert isinstance(embedded['at'], int)
    assert {row['id']: row for row in embedded['rows'] if row['source'] == 'registered'} == records
    return records


def baseline(pilot):
    state = pilot.status()
    assert pilot.port != 17836 and state['mode'] == 'pilot'
    pilot.action('pause')
    pilot.action('new', title=TITLE, detail='隔离测试用合成资料。')
    return pilot.status()['items'][0]['id']


def business_state(pilot):
    status = pilot.status()
    assert status['paused'] and not status['busy']
    assert status['team']['gateway']['codex']['pending'] is None
    return (status['items'], status['executor_seat'], status['team']['gateway'],
            status['team']['command_center'])


def rejected(pilot, payload, *, actor=1):
    # Ignore the response body so an unexpected server response cannot expose a credential.
    status = pilot.call('agents', payload, actor=actor, want=None)
    assert status in {400, 403, 404, 409, 422}, (payload['op'], status)


def check_credentials(pilot, payload):
    origin = f'http://127.0.0.1:{pilot.port}'
    headers = {'Origin': origin, 'Content-Type': 'application/json',
               'X-Workflow-Access': pilot.access, 'X-Workflow-Token': pilot.token}
    for invalid in ({'X-Workflow-Token': ''}, {'X-Workflow-Access': ''},
                    {'Origin': 'http://127.0.0.1:1'}):
        conn = HTTPConnection('127.0.0.1', pilot.port, timeout=10)
        try:
            conn.request('POST', '/api/agents', json.dumps(payload), headers | invalid)
            result = conn.getresponse()
            assert result.status in {401, 403}, result.status
        finally:
            conn.close()


def rows(pilot, job):
    registration = register(job=job)
    parent = pilot.call('agents', registration)
    assert pilot.call('agents', registration) == parent
    rejected(pilot, registration | {'activity': 'waiting'})
    child = pilot.call('agents', register(role='worker', provider='deepseek-harness',
                                          job=job, parent=parent['id'], activity='idle',
                                          effort='medium', branch='demo-branch',
                                          worktree='demo-tree', resource='demo-slot'))
    assert parent['id'] != child['id']
    assert all(re.fullmatch(r'A[1-9][0-9]*', row['id']) and row['version'] == 1
               for row in (parent, child))
    return parent, child


def api_trial(pilot):
    job = baseline(pilot)
    pilot.seats[OBSERVER] = pilot.call('seat', dict(op='observe', actor=OBSERVER))['seat']
    before = business_state(pilot)
    assert snapshot(pilot) == {}
    valid = register(job=job)
    check_credentials(pilot, valid)
    rejected(pilot, valid, actor=OBSERVER)
    rejected(pilot, register(job=job + 1000))
    rejected(pilot, register(job=job, parent='A9999'))
    rejected(pilot, register(job=job, unexpected='synthetic unknown field'))
    assert snapshot(pilot) == {}

    parent, child = rows(pilot, job)
    parent_id, child_id = parent['id'], child['id']
    initial = snapshot(pilot)
    assert initial[parent_id]['parent'] is None
    assert initial[child_id]['parent'] == parent_id
    for row in initial.values():
        assert row['job'] == job and row['liveness'] == 'fresh'
        assert row['progress'] is None and row['model'] == 'demo-model'
        assert {'heartbeat', 'updated', 'started', 'alerts', 'usage'} <= row.keys()
    assert initial[child_id]['activity'] == 'idle'
    assert initial[child_id]['provider'] == 'deepseek-harness'
    assert initial[child_id]['role'] == 'worker'
    assert initial[child_id]['branch'] == 'demo-branch'
    assert initial[child_id]['resource'] == 'demo-slot'
    assert initial[child_id]['worktree'] == 'demo-tree'

    heartbeat = command('heartbeat', id=child_id, version=1, activity='running')
    reply = pilot.call('agents', heartbeat)
    assert reply['version'] == 2
    pulsed = snapshot(pilot)
    assert pulsed[child_id]['progress'] is None
    assert pulsed[child_id]['activity'] == 'running'
    assert pilot.call('agents', heartbeat) == reply
    assert snapshot(pilot) == pulsed
    rejected(pilot, command('progress', id=child_id, version=1, activity='waiting'))
    rejected(pilot, command('finish', id=parent_id, version=1, activity='ended'))
    assert snapshot(pilot) == pulsed

    progress = command('progress', id=child_id, version=reply['version'],
                       activity='waiting', usage=120)
    child = pilot.call('agents', progress)
    progressed = snapshot(pilot)[child_id]
    assert progressed['progress'] is not None and progressed['usage'] == 120
    rejected(pilot, command('progress', id=child_id, version=child['version'],
                            activity='blocked', usage=100))
    rejected(pilot, command('heartbeat', id=child_id, version=child['version'],
                            activity='blocked', usage=2**53))
    assert pilot.call('agents', heartbeat) == reply
    rejected(pilot, heartbeat | {'version': child['version']})
    rejected(pilot, valid | {'request': heartbeat['request']})
    assert snapshot(pilot)[child_id] == progressed

    assert business_state(pilot) == before
    pilot.kill()
    pilot.start()
    # Startup can renew approval request identity for the new host epoch.
    restarted = business_state(pilot)
    # Compare stable job identity and dispatch accounting across host generations.
    old_items, old_seat, old_gateway, _ = before
    new_items, new_seat, new_gateway, _ = restarted
    for field in ('id', 'title', 'state', 'run'):
        assert [item[field] for item in new_items] == [item[field] for item in old_items], field
    assert old_seat['occupied'] == new_seat['occupied'] == 0
    assert old_seat['run'] is None and new_seat['run'] is None
    for field in ('pending', 'used', 'remaining', 'codex_used', 'deepseek_used'):
        assert old_gateway['codex'][field] == new_gateway['codex'][field], field
    cold = snapshot(pilot)
    assert set(cold) == {parent_id, child_id}
    assert all(row['liveness'] == 'stale' for row in cold.values())
    assert cold[child_id]['progress'] == progressed['progress']
    assert cold[child_id]['heartbeat'] == progressed['heartbeat']
    # A replay made before the restart must not count as fresh contact.
    assert pilot.call('agents', progress) == child
    assert snapshot(pilot) == cold
    child = mutate(pilot, child, 'heartbeat', 'blocked')
    awake = snapshot(pilot)
    assert awake[child_id]['liveness'] == 'fresh' and awake[parent_id]['liveness'] == 'stale'
    assert awake[child_id]['progress'] == progressed['progress']
    assert awake[child_id]['usage'] == 120

    child = mutate(pilot, child, 'finish', 'ended')
    mutate(pilot, parent, 'finish', 'failed')
    closed = snapshot(pilot)
    assert closed[child_id]['liveness'] == closed[parent_id]['liveness'] == 'ended'
    assert closed[child_id]['activity'] == 'ended' and closed[parent_id]['activity'] == 'failed'
    rejected(pilot, command('heartbeat', id=child_id, version=child['version'], activity='running'))
    assert snapshot(pilot) == closed and business_state(pilot) == restarted


def browser_trial(pilot):
    job = baseline(pilot)
    before = business_state(pilot)
    parent, child = rows(pilot, job)
    script = Path(__file__).with_name('agent_sessions_ui.cjs')
    with subprocess.Popen(['node', script, str(pilot.port), parent['id'], child['id'],
                           str(job), TITLE], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True, encoding='utf8') as browser:
        lines = Queue()

        def read_handshake():
            for _ in range(2):
                lines.put(browser.stdout.readline().strip())

        Thread(target=read_handshake, daemon=True).start()
        try:
            pair = lines.get(timeout=40)
            if not re.fullmatch(r'[a-f0-9]{20}', pair):
                raise RuntimeError('Pilot browser pairing failed')
            pilot.call('approve-browser', dict(code=pair))
            if lines.get(timeout=35) != 'READY':
                raise RuntimeError('Agent page did not open')
            mutate(pilot, child, 'progress', 'blocked', usage=240)
            output, _ = browser.communicate('REFRESH\n', timeout=85)
            if browser.returncode or output.strip() != 'PASS':
                raise RuntimeError('Agent browser did not confirm completion')
        finally:
            if browser.poll() is None:
                browser.kill()
    assert business_state(pilot) == before


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('executable', type=Path)
    exe = parser.parse_args().executable
    if not exe.is_absolute() or not exe.is_file():
        parser.error('Pass an absolute path to a dedicated test executable')
    with trial(exe) as pilot:
        api_trial(pilot)
    print('PASS isolated agent lifecycle, authorization and dispatch invariants', flush=True)
    with trial(exe) as pilot:
        browser_trial(pilot)
    print('PASS isolated browser expansion, refresh and original ticket navigation')


if __name__ == '__main__':
    main()
