"""Verify read-only command receipts and settlement replay on a disposable Pilot.

python -I -B -X utf8 checks/s714_settle.py WORKFLOW_EXE S7_FIXTURE_EXE
"""
import argparse
from contextlib import closing
from hashlib import sha256
from http.client import HTTPConnection
import json
from pathlib import Path
import sqlite3
import sys
import time
from uuid import uuid4

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE))
from s4b_web import budget
from s7_native import MARKER, approval, calls, check_runs, native, quiet, scoped_budget, trial, wait_for
from s714_snapshot import active, snapshot


def until(check, label):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        value = check()
        if value is not None:
            return value
        time.sleep(.05)
    raise TimeoutError(label)


def operations(state):
    audit = state['team']['command_center']['audit']
    assert audit['ok'] and not audit['legacy']
    return audit['operations']


def original_receipt(state, run):
    rows = [row for row in operations(state) if row['event'] == 'receipt' and row['run'] == run]
    assert len(rows) <= 1
    return rows[0] if rows else None


def command_receipt(p, cmd, *, recorded=None, actor=1, want=200):
    before = active(p)['head']
    response = p.call('command/receipt', cmd, actor=actor, want=want)
    if want == 200:
        assert type(recorded) is bool
        expected = dict(ok=True, result=dict(request=cmd['request'], recorded=recorded))
        assert response == expected and type(response['result']['recorded']) is bool
    else:
        assert response['ok'] is False and 'result' not in response
    assert active(p)['head'] == before


def send_unread(p, connection, cmd):
    headers = {'Origin': f'http://127.0.0.1:{p.port}', 'Content-Type': 'application/json',
               'X-Workflow-Access': p.access, 'X-Workflow-Token': p.token}
    connection.request('POST', '/api/command', json.dumps(cmd).encode('utf8'), headers)


def register_first(p):
    cmd = dict(op='new', title='结算确认丢失的原单', detail='S7-A1', request=str(uuid4()))
    command_receipt(p, cmd, recorded=False)
    with closing(HTTPConnection('127.0.0.1', p.port, timeout=10)) as unacknowledged:
        send_unread(p, unacknowledged, cmd)
        state = wait_for(p, lambda s: bool(s['items']), 'original registration missing')

    original, = state['items']
    assert (original['id'], original['title'], original['detail']) == (1, cmd['title'], cmd['detail'])
    assert original['state'] == 'queued' and original['attempt'] == original['run'] == 0
    command_receipt(p, cmd, recorded=True)
    assert p.status()['items'] == [original]
    p.issue(4)
    p.view(4)  # Confirm this is a live seat credential before testing the master-only route.
    command_receipt(p, cmd, actor=4, want=403)
    return cmd


def settlement_revision(p, before, observed, cmd, held, committed, receipt):
    assert p.p.poll() is not None, 'pilot must release the exclusive writer before journal inspection'
    generation = active(p)['generation']
    assert type(generation) is int and generation > 0
    database = p.path / 'ledger' / f'ledger-{generation}.sqlite'
    with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True, timeout=5)) as db:
        entries = [(seq, json.loads(payload)) for seq, payload in db.execute(
            'SELECT seq, payload FROM journal WHERE seq > ? AND seq <= ? ORDER BY seq',
            (before, observed))]
    print(json.dumps(dict(before=before, observed=observed,
                          revisions=[dict(revision=seq, buckets=sorted({bucket for bucket, _, _ in changes}))
                                     for seq, changes in entries])), file=sys.stderr, flush=True)
    assert [seq for seq, _ in entries] == list(range(before + 1, observed + 1))

    requests = [(seq, key, json.loads(bytes(raw))) for seq, changes in entries
                for bucket, key, raw in changes if bucket == 'web_requests']
    (recovered, request, stored), = requests
    assert request == cmd['request'] and all(stored[name] == value for name, value in cmd.items())

    def value(changes, key):
        copies = [json.loads(bytes(raw)) for bucket, name, raw in changes if (bucket, name) == ('office', key)]
        assert copies, 'transaction lacks required office record'
        return copies[-1]

    projection_keys = {('office', 'command_center'), ('office', 'command_audit_tip'), ('office', 'v1')}
    for seq, changes in entries:
        keys = {(bucket, key) for bucket, key, _ in changes}
        center = value(changes, 'command_center')
        office = value(changes, 'v1')
        endpoint = held if seq < recovered else committed
        assert center['operations'] == operations(endpoint)
        assert office['items'] == endpoint['items']
        assert office['native']['pending'] == native(endpoint)['pending']
        assert office['native']['used'] == native(endpoint)['used']
        if seq == recovered:
            assert projection_keys <= keys and ('resources', 'arbiter') in keys
            assert ('schedule', f"progress-{cmd['id']}") in keys
            original, = [row for row in center['operations']
                         if row['event'] == 'receipt' and row['run'] == cmd['run']]
            assert original == receipt and original['facts']['request'] == request
        else:
            # A scheduler-driven notice/approval projection may write its own
            # revision. It must leave operations and the execution state intact.
            assert keys == projection_keys
    return recovered


def exercise(p):
    registered = register_first(p)
    p.action('new', title='恢复后继续的原后继单', detail='S7-A2')
    permit = scoped_budget(p, 3, groups=[1])
    running = wait_for(p, lambda s: s['busy'] and bool(calls(p)), 'fixture work did not start')
    first_epoch = running['team']['gateway']['epoch']
    assert running['mode'] == 'pilot' and running['pid'] == p.p.pid
    assert [job['id'] for job in running['items']] == [1, 2]
    item = running['items'][0]
    run, attempt = item['run'], item['attempt']
    first_call, = calls(p)
    assert first_call[:2] == (run, 'work') and attempt == 1
    assert native(running)['pending'] == run and native(running)['used'] == 1
    p.action('pause')
    budget(p, 0)
    p.kill()
    assert p.p.returncode != 0
    (p.work / 'release-first').touch()
    result = p.path / 'runs' / str(run) / 'result.json'
    raw = until(lambda: result.read_bytes() if result.is_file() else None, 'original fixture receipt missing')
    saved = json.loads(raw)
    assert saved['run'] == run and saved['thread'] == first_call[2] and not saved['fault']
    result_sha256 = sha256(raw).hexdigest()

    p.start()

    def pending():
        state = p.status()
        assert not state['issue'] and state['paused'] and state['pid'] == p.p.pid
        assert state['items'][0]['run'] == run and calls(p) == [first_call]
        return state if state['items'][0]['state'] == 'uncertain' else None

    held = until(pending, 'original run did not become uncertain')
    second_epoch = held['team']['gateway']['epoch']
    assert second_epoch != first_epoch and native(held)['pending'] == run
    assert native(held)['used'] == 1 and held['executor_seat']['run'] == run
    assert original_receipt(held, run) is None
    before = active(p)['head']
    request = str(uuid4())
    cmd = dict(op='recover', id=1, attempt=attempt, run=run, reason='隔离试验核对原件', request=request)
    command_receipt(p, cmd, recorded=False)

    def settled():
        state = p.status()
        assert not state['issue'] and state['paused']
        receipt = original_receipt(state, run)
        return (state, receipt) if receipt is not None else None

    # Allow the complete request to reach the writer, but never read its reply.
    # A separate client confirms the durable outcome before killing this host.
    with closing(HTTPConnection('127.0.0.1', p.port, timeout=10)) as unacknowledged:
        send_unread(p, unacknowledged, cmd)
        committed, receipt = until(settled, 'original settlement did not commit')
        assert (receipt['job'], receipt['attempt'], receipt['phase']) == (1, attempt, 'work')
        facts = receipt['facts']
        assert facts['request'] == request and facts['source'] == 'manual' and facts['valid']
        assert facts['result_sha256'] == result_sha256
        assert native(committed)['pending'] is None and native(committed)['used'] == 1
        assert committed['executor_seat']['state'] == 'free' and calls(p) == [first_call]
        settled_head = active(p)['head']
        p.kill()
        assert p.p.poll() not in (None, 0)

    recovered = settlement_revision(p, before['revision'], settled_head['revision'],
                                    cmd, held, committed, receipt)

    p.start()
    assert active(p)['head'] == settled_head
    command_receipt(p, cmd, recorded=True)
    command_receipt(p, registered, recorded=True)
    replay = quiet(p, 1)
    assert replay['paused'] and not native(replay)['enabled']
    assert replay['team']['gateway']['epoch'] not in (first_epoch, second_epoch)
    assert replay['items'] == committed['items'] and original_receipt(replay, run) == receipt
    assert active(p)['head'] == settled_head
    assert p.call('command', cmd) == {'ok': True, 'action': 'ok'}
    rejected = dict(cmd, request=str(uuid4()))
    p.call('command', rejected, want=409)
    command_receipt(p, rejected, recorded=False)  # No recorded command supplies no authority to resend.
    conflicting = dict(cmd, reason='修改原请求的理由')
    command_receipt(p, conflicting, want=409)
    p.call('command', conflicting, want=409)
    for op in ('backup', 'stop', 'restart', 'publish', 'restore'):
        command_receipt(p, dict(op=op, request=str(uuid4())), want=409)
    assert p.call('team', permit)['result'] == {'replay': True}
    after_replay = p.status()
    assert after_replay['revision'] == replay['revision'] and active(p)['head'] == settled_head
    assert operations(after_replay) == operations(replay) and calls(p) == [first_call]

    p.action('resume')
    approval(p, 1, 1)
    scoped_budget(p, 2, groups=[1])
    first = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'original check and review')['items'][0]
    assert first['id'] == 1 and first['attempt'] == attempt
    p.action('accept', id=1, attempt=attempt, run=first['run'])
    ready = approval(p, 3, 2)
    next_item = ready['items'][1]
    assert next_item['id'] == 2 and next_item['state'] == 'queued'
    assert next_item['attempt'] == next_item['run'] == 0
    scoped_budget(p, 3, groups=[2])
    second = wait_for(p, lambda s: s['items'][1]['state'] == 'acceptance', 'registered successor work')['items'][1]
    p.action('accept', id=2, attempt=second['attempt'], run=second['run'])
    final = quiet(p, 6)
    check_runs(p, final, 2)
    assert final['items'][0] == ready['items'][0]
    assert [(j['id'], j['state']) for j in final['items']] == [(1, 'done'), (2, 'done')]
    assert native(final)['codex_used'] == 6 and native(final)['deepseek_used'] == 0
    assert original_receipt(final, run) == receipt and calls(p)[0] == first_call
    expected = [(item_id, n, phase) for item_id, group in ((1, calls(p)[:3]), (2, calls(p)[3:]))
                for n, phase, _ in group]
    for event in ('reserved', 'launched', 'receipt'):
        assert [(o['job'], o['run'], o['phase']) for o in operations(final) if o['event'] == event] == expected
    assert [row['job'] for row in operations(final) if row['event'] == 'accepted'] == [1, 2]

    cold = snapshot(p, stop=True)
    audit_request, = [seq for seq, encoded in cold.entries
                      if any(bucket == 'web_requests' and key == request for bucket, key, _ in json.loads(encoded))]
    assert audit_request == recovered
    registration, = [(seq, json.loads(bytes(raw))) for seq, encoded in cold.entries
                     for bucket, key, raw in json.loads(encoded)
                     if bucket == 'web_requests' and key == registered['request']]
    registration_head, stored_new = registration
    assert registration_head < audit_request
    assert all(stored_new[name] == value for name, value in registered.items())
    assert not any(bucket == 'web_requests' and key == rejected['request']
                   for _, encoded in cold.entries for bucket, key, _ in json.loads(encoded))
    print(json.dumps(dict(synthetic=True, job=1, run=run, attempt=attempt, request=request,
                          result_sha256=result_sha256, settlement_head=audit_request, final_head=cold.seq,
                          registration_head=registration_head,
                          process_interruptions=2, accepted=[1, 2], successor_run=expected[3][1],
                          codex_calls=6, quota_used=6)), flush=True)


def scenario(p):
    try:
        exercise(p)
    except BaseException:
        p.kill()
        (p.work / 'release-first').touch(exist_ok=True)

        def drained():
            if all(marker.read_bytes() == b'sealed' or marker.with_name('result.json').is_file()
                   for marker in (p.path / 'runs').glob('*/started')):
                return True
            return None

        until(drained, 'synthetic executor did not close its result before cleanup')
        raise


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    args = parser.parse_args()
    exe, fixture = args.exe.resolve(strict=True), args.fixture.resolve(strict=True)
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('请启用断言并使用独立的 S7 合成执行器')
    digest, fixture_digest = sha256(exe.read_bytes()).hexdigest(), sha256(fixture.read_bytes()).hexdigest()
    print('host', digest, 'fixture', fixture_digest, flush=True)
    trial(exe, fixture, digest, scenario)
