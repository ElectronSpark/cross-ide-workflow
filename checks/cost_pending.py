"""Disposable Pilot regression for an exited DeepSeek operation with no result.

python -I -B -X utf8 checks/cost_pending.py WORKFLOW_EXE
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from uuid import UUID, uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from dsh_models import approve, setup
from s7_native import MARKER, calls, native, scoped_budget, trial
from s76 import post
from s714_receipt_actions import envelope, restart
from s714_settle import command_receipt, operations, until


def run_events(state, run):
    return [row for row in operations(state) if row['run'] == run]


def reject(p, command):
    p.call('command', command, want=409)


def publish_late_result(directory, request):
    """Publish the exact provider binding a valid simulated late result needs."""
    operation = request['maker']['operation']
    thread = str(UUID(hex=operation))
    candidate = 'candidate-late-deepseek'
    handoff = dict(operation=operation, run=request['run'], text=candidate,
                   input_sha256=sha256(request['prompt'].encode()).hexdigest(),
                   text_sha256=sha256(candidate.encode()).hexdigest(),
                   request_sha256=sha256(b'pilot').hexdigest(), input_tokens=1, output_tokens=1)
    result = dict(run=request['run'], thread=thread, text=candidate, fault='')
    for name, payload in (('handoff.json', handoff), ('result.json', result)):
        temp = directory / (name + '.fixture')
        temp.write_text(json.dumps(payload), encoding='utf-8')
        temp.replace(directory / name)


def detached_state(state, run):
    job = state['items'][0]
    gate = native(state)
    assert job['state'] == 'blocked' and not job['candidate'] and not job['review']
    assert gate['pending'] is None and gate['remaining'] == 0
    assert (gate['used'], gate['deepseek_used'], gate['codex_used']) == (1, 1, 0)
    assert state['executor_seat']['state'] == 'free'
    rows = run_events(state, run)
    charge, = [row for row in rows if row['event'] == 'cost_pending']
    assert charge['job'] == 1 and charge['phase'] == 'work'
    assert charge['facts']['provider']['model'] == 'deepseek-v4-pro'
    assert charge['facts']['provider']['charge'] == 'pending'
    assert not any(row['event'] == 'receipt' for row in rows)
    return job, rows


def scenario(p):
    (p.path / 'cost-missing').touch()
    answer, grant = setup(p)
    approve(p, answer)
    post(p, 'activate', **grant)

    def launched():
        state = p.status()
        job = state['items'][0]
        if any(row['event'] == 'launched' for row in run_events(state, job['run'])):
            assert native(state)['pending'] is not None
            return job

    original = until(launched, 'pilot provider launched')
    run = original['run']
    command = envelope('detach_charge', original, reason='pilot process and absent result checked')
    reject(p, command)
    reject(p, dict(command, request=str(uuid4()), run=run + 1))

    directory = p.path / 'runs' / str(run)
    original_files = {name: (directory / name).read_bytes() for name in ('input.json', 'started')}
    assert not (directory / 'result.json').exists() and not calls(p)

    def awaiting():
        state = p.status()
        if state['items'][0]['state'] != 'uncertain':
            return None
        assert native(state)['pending'] is not None
        assert (native(state)['used'], native(state)['deepseek_used']) == (1, 1)
        return state

    pending = until(awaiting, 'pilot operation awaiting reconciliation')
    assert pending['scheduler']['watch_until'] is not None
    reject(p, command)
    until(lambda: p.status()['scheduler']['watch_until'] is None or None,
          'pilot observation window expired')
    reject(p, dict(command, request=str(uuid4()), attempt=original['attempt'] + 1))
    original_input = directory / 'input.json'
    original_input.write_bytes(original_files['input.json'] + b' ')
    reject(p, command)
    original_input.write_bytes(original_files['input.json'])
    command_receipt(p, command, recorded=False)
    assert p.call('command', command) == {'ok': True, 'action': 'ok'}
    # Wait for the post-command scheduler pass before opening the Windows ledger
    # anchor for the read-only receipt invariant.
    settled, audit = detached_state(p.status(), run)
    command_receipt(p, command, recorded=True)
    assert audit[:len(run_events(pending, run))] == run_events(pending, run)
    assert p.call('command', command) == {'ok': True, 'action': 'ok'}
    reject(p, dict(command, reason='same command ID with different evidence'))
    reject(p, dict(command, request=str(uuid4())))
    assert detached_state(p.status(), run) == (settled, audit)
    assert all((directory / name).read_bytes() == raw for name, raw in original_files.items())

    p.action('pause')
    restart(p)
    assert detached_state(p.status(), run) == (settled, audit)
    command_receipt(p, command, recorded=True)
    assert p.call('command', command) == {'ok': True, 'action': 'ok'}
    reject(p, dict(command, request=str(uuid4())))
    assert not (directory / 'result.json').exists() and not calls(p)

    publish_late_result(directory, json.loads(original_files['input.json']))
    late_files = {name: (directory / name).read_bytes() for name in ('handoff.json', 'result.json')}
    reject(p, dict(command, op='recover', request=str(uuid4())))
    p.action('resume')
    p.action('retry', id=settled['id'], attempt=settled['attempt'], run=settled['run'],
             reason='pilot separately approved Codex continuation')
    before = p.status()
    assert before['items'][0]['state'] == 'queued'
    assert native(before)['remaining'] == 0 and not calls(p)
    scoped_budget(p, 3, groups=[1])
    resumed = until(lambda: reviewed(p, 1), 'original job reviewed by the Codex fixture')
    assert resumed['candidate'] == 'candidate-S7-A1'
    assert resumed['review'] == 'PASS\nverified-S7-A1'
    assert resumed['run'] != run
    assert len(calls(p)) == 3

    current = p.status()
    gate = native(current)
    assert (gate['used'], gate['deepseek_used'], gate['codex_used']) == (4, 1, 3)
    assert gate['route'] is None and gate['models'] is None
    followup = [row for row in operations(current) if row['job'] == 1 and row['run'] != run
                and row['event'] == 'reserved']
    assert [row['phase'] for row in followup] == ['work', 'check', 'review']
    assert all(row['facts']['selection']['executor'] == 'codex' for row in followup)
    assert run_events(current, run) == audit

    p.action('accept', id=1, attempt=resumed['attempt'], run=resumed['run'])
    p.action('new', title='后续独立隔离工单', detail='S7-A2')
    scoped_budget(p, 3, groups=[2])
    other = until(lambda: reviewed(p, 2), 'independent job reviewed by the Codex fixture')
    assert other['candidate'] == 'candidate-S7-A2' and other['review'] == 'PASS\nverified-S7-A2'
    final = p.status()
    gate = native(final)
    assert final['items'][0]['state'] == 'done' and run_events(final, run) == audit
    assert gate['pending'] is None and gate['remaining'] == 0
    assert (gate['used'], gate['deepseek_used'], gate['codex_used']) == (7, 1, 6)
    assert [phase for _, phase, _ in calls(p)] == ['work', 'check', 'review'] * 2
    assert all((directory / name).read_bytes() == raw
               for name, raw in (original_files | late_files).items())


def reviewed(p, idx):
    state = p.status()
    assert not state['issue']
    job = state['items'][idx - 1]
    assert job['id'] == idx and job['state'] not in ('blocked', 'uncertain')
    return job if job['state'] == 'acceptance' else None


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    exe = cli.parse_args().exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix='workflow-cost-pending-fixture-') as tmp:
        fixture = Path(tmp) / 's7_fixture.exe'
        source = Path(__file__).resolve().with_name('s7_fixture.rs')
        subprocess.run(['rustc', '--edition', '2021', source, '-o', fixture], cwd=tmp, check=True)
        assert MARKER.encode('ascii') in fixture.read_bytes()
        digest = sha256(exe.read_bytes()).hexdigest()
        print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
        trial(exe, fixture, digest, scenario)
        print('cost_pending Pilot regression passed')
