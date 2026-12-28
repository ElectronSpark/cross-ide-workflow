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
import cost_pending
import s712_escalation as escalation
from s7_native import MARKER, approval, calls, check_runs, quiet, scoped_budget, trial, wait_for


def host_rows(p):
    projection = p.call('agents')
    assert projection['ok'] is True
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


def audit_browser(p, run, mode='audit', case_id=None, previous=None):
    before = p.status()
    assert p.port != 17836 and before['mode'] == 'pilot' and not before['busy']
    script = Path(__file__).with_name('agent_sessions_ui.cjs')
    args = ['node', script, str(p.port), mode, str(run)]
    if case_id is not None:
        args.append(str(case_id))
    if previous is not None:
        args.append(str(previous))
    with subprocess.Popen(args,
                          stdout=subprocess.PIPE, text=True, encoding='utf8') as browser:
        try:
            pair = browser.stdout.readline().strip()
            if not re.fullmatch(r'[a-f0-9]{20}', pair):
                raise RuntimeError('Pilot browser pairing failed')
            p.call('approve-browser', dict(code=pair))
            output, _ = browser.communicate(timeout=75)
            if browser.returncode or output.strip() != 'PASS':
                raise RuntimeError('Host session browser did not confirm completion')
        finally:
            if browser.poll() is None:
                browser.kill()
    after = p.status()
    for field in ('revision', 'items', 'executor_seat'):
        assert before[field] == after[field]
    for field in ('escalations', 'gateway'):
        assert before['team'][field] == after['team'][field]
    for field in ('answers', 'permits', 'audit'):
        assert before['team']['command_center'][field] == after['team']['command_center'][field]


def pending_charge(p, browser):
    # Includes cold reopen, a rejected late handoff, continuation, acceptance and another job.
    cost_pending.scenario(p)
    state = p.status()
    operations = state['team']['command_center']['audit']['operations']
    charge, = [entry for entry in operations if entry['event'] == 'cost_pending']
    run = charge['run']
    rows = host_rows(p)
    row = rows[f'R{run}']
    assert row['activity'] == row['liveness'] == 'ended' and not row['runner']
    assert row['cost_pending'] and row['alerts'] == ['cost_pending']
    assert row['receipt_state'] is row['usage'] is row['progress'] is None
    assert all(not other['cost_pending'] and not other['alerts']
               for other in rows.values() if other['run'] != run)
    if browser:
        audit_browser(p, run, 'cost_pending')
    assert host_rows(p) == rows and len(calls(p)) == 6
    print('PASS cost_pending Pilot and session after continuation')


def same_case(p, browser):
    escalation.setup(p)
    report = dict(escalation.REPORT, kind='blocked')
    signal = 'BLOCKED\n' + json.dumps(report, ensure_ascii=False)
    (p.work / 's712-report').write_text(json.dumps(signal), encoding='ascii')
    escalation.approve(p, 1)
    first = escalation.wait_job(p, 1, 'blocked')['run']
    _, initial = escalation.basis(p)
    case = initial['id']
    assert initial['report'] == report and initial['run'] == first
    assert host_rows(p)[f'R{first}']['alerts'] == ['decision_pending']
    if browser:
        quiet(p, 1)
        audit_browser(p, first, 'suggested', case)
    original_evidence = '首次上报时核对了输入字段'
    escalation.decide(p, 'supplement', original_evidence)
    assert escalation.decide(p, 'reject', '保留原目标，复查输入约束')['state'] == 'closed'
    quiet(p, 1)
    assert host_rows(p)[f'R{first}']['alerts'] == []
    escalation.approve(p, 1)
    second = escalation.wait_job(p, 1, 'blocked')['run']
    assert first != second
    quiet(p, 2)
    rows = host_rows(p)
    for item in rows.values():
        assert item['activity'] == item['liveness'] == 'ended'
        assert item['receipt_state'] == 'blocked' and item['progress']
        assert item['escalation']['id'] == case
        assert escalation.REPORT['proposal'] not in json.dumps(item, ensure_ascii=False)
    assert rows[f'R{first}']['escalation']['state'] == 'history'
    assert rows[f'R{first}']['alerts'] == []
    assert rows[f'R{second}']['escalation']['state'] == 'open'
    assert rows[f'R{second}']['alerts'] == ['decision_pending']
    assert escalation.decide(p, 'supplement', original_evidence)['unchanged']
    escalation.decide(p, 'resume', '原补证不构成新依据', want=409)
    if browser:
        audit_browser(p, second, 'needs_evidence', case, first)
    escalation.decide(p, 'supplement', '新实测已核对空列表样例')
    assert host_rows(p) == rows  # A supplement alone does not close the decision.
    if browser:
        audit_browser(p, second, 'decision_pending', case)
    assert escalation.decide(p, 'resume', '按原约束续办')['state'] == 'closed'
    current = quiet(p, 2)
    assert current['items'][0]['state'] == 'queued'
    rows[f'R{second}']['escalation']['state'] = 'closed'
    rows[f'R{second}']['alerts'] = []
    assert host_rows(p) == rows
    if browser:
        audit_browser(p, second, 'closed', case)
    assert host_rows(p) == rows and len(calls(p)) == 2
    print('PASS original run binding, repeated escalation, supplement and resumption')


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
    trial(exe, fixture, digest, lambda p: same_case(p, args.browser))
    trial(exe, fixture, digest, lambda p: pending_charge(p, args.browser))
    print('agent host sessions: live runner, three settled stages, sealed run, cold reopen and redaction passed')


if __name__ == '__main__':
    main()
