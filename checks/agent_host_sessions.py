"""Verify host session projections against an isolated S7 synthetic executor.

python -I -B -X utf8 checks/agent_host_sessions.py EXE FIXTURE_EXE [--browser]
"""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import MARKER, approval, calls, check_runs, quiet, scoped_budget, trial, wait_for


def host_rows(p):
    projection = p.call('agents')
    payload = json.dumps(projection, ensure_ascii=False, separators=(',', ':'))
    private = [p.access, p.token, 'candidate-S7-A1', 'verified-S7-A1']
    private.extend(thread for _, _, thread in calls(p))
    assert all(value and value not in payload for value in private)
    return {row['id']: row for row in projection['rows'] if row['source'] == 'host'}


def check_completed(rows, call_log):
    assert [phase for _, phase, _ in call_log] == ['work', 'check', 'review']
    for role, (run, _, _) in zip(('worker', 'check', 'reviewer'), call_log):
        row = rows[f'R{run}']
        assert row['run'] == run and row['job'] == 1 and row['role'] == role
        assert row['activity'] == row['liveness'] == 'ended'
        assert type(row['progress']) is int and row['progress'] > 0


def audit_browser(p, run):
    assert p.port != 17836 and p.status()['mode'] == 'pilot'
    script = Path(__file__).with_name('agent_sessions_ui.cjs')
    with subprocess.Popen(['node', script, str(p.port), 'audit', str(run)],
                          stdout=subprocess.PIPE, text=True, encoding='utf8') as browser:
        try:
            pair = browser.stdout.readline().strip()
            assert re.fullmatch(r'[a-f0-9]{20}', pair)
            p.call('approve-browser', dict(code=pair))
            output, _ = browser.communicate(timeout=75)
            assert browser.returncode == 0 and output.strip() == 'PASS'
        finally:
            if browser.poll() is None:
                browser.kill()


def delivered(p, browser=False):
    p.action('new', title='Synthetic agent observation', detail='S7-A1')
    approval(p, 0, 1)
    scoped_budget(p, 3, groups=[1])
    state = wait_for(p, lambda s: s['busy'] and len(calls(p)) == 1, '首张原票实领')
    run = state['items'][0]['run']
    first = host_rows(p)[f'R{run}']
    assert first['run'] == run and first['job'] == 1 and first['role'] == 'worker'
    assert first['runner'] is True and first['activity'] == 'running'
    assert first['liveness'] == 'fresh'
    assert first['heartbeat'] is None and first['progress'] is None
    assert not (p.work / 'release-first').exists()

    (p.work / 'release-first').touch()
    wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '三段合成回件')
    state = quiet(p, 3)
    check_runs(p, state, 1)
    call_log = calls(p)
    before = host_rows(p)
    assert set(before) == {f'R{run}' for run, _, _ in call_log}
    check_completed(before, call_log)

    p.action('stop')
    assert p.p.wait(15) == 0
    p.start()
    restored = quiet(p, 3)
    assert restored['items'][0]['state'] == 'acceptance'
    assert calls(p) == call_log
    after = host_rows(p)
    assert set(after) == set(before)
    check_completed(after, call_log)
    assert [after[key]['progress'] for key in before] == [row['progress'] for row in before.values()]

    job = restored['items'][0]
    last = f"R{job['run']}"
    assert after[last]['usage'] is None  # This synthetic Codex fixture emits no meter.
    p.action('accept', id=job['id'], attempt=job['attempt'], run=job['run'])
    accepted = quiet(p, 3)
    assert accepted['items'][0]['state'] == 'done' and calls(p) == call_log
    settled = host_rows(p)
    assert set(settled) == set(after)
    check_completed(settled, call_log)
    assert settled[last]['progress'] == after[last]['progress']
    assert settled[last]['usage'] == after[last]['usage']
    if browser:
        audit_browser(p, job['run'])
        assert calls(p) == call_log and p.status()['revision'] == accepted['revision']
        assert host_rows(p) == settled
        print('PASS settled host review links to original audit and back')


def sealed(p):
    (p.work / 'release-first').touch()
    p.action('new', title='Synthetic sealed observation', detail='S7-A1')
    first = approval(p, 0, 1)['serial'] + 1
    path = p.path / 'runs' / str(first)
    path.mkdir()
    scoped_budget(p, 4, groups=[1], retry_unstarted=True)
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '封存后有界恢复')
    assert state['items'][0]['attempt'] == 2
    assert (path / 'started').read_bytes() == b'sealed'
    assert not (path / 'result.json').exists()
    call_log = calls(p)
    assert all(run > first for run, _, _ in call_log)
    rows = host_rows(p)
    assert set(rows) == {f'R{first}'} | {f'R{run}' for run, _, _ in call_log}
    row = rows[f'R{first}']
    assert row['run'] == first and row['job'] == 1 and row['role'] == 'worker'
    assert row['activity'] == 'failed' and row['progress'] is None
    check_completed(rows, call_log)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--browser', action='store_true')
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    fixture = args.fixture.resolve(strict=True)
    fixture_bytes = fixture.read_bytes()
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture_bytes:
        raise SystemExit('请启用断言并指定独立编译的 checks/s7_fixture.rs 假执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    trial(exe, fixture, digest, lambda p: delivered(p, args.browser))
    trial(exe, fixture, digest, sealed)
    print('agent host sessions: live runner, three settled stages, sealed run, cold reopen and redaction passed')


if __name__ == '__main__':
    main()
