"""S7.16b one-send receipt confirmation on an isolated Pilot and local Git.

python -I -B -X utf8 checks/s716_receipt.py ABS_HOST
"""
import argparse
from hashlib import sha256
from http.client import RemoteDisconnected
import json
from pathlib import Path
import sys
import tempfile
import time
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_receipt
from remote_events import MAIN, observe
from s4_web import trial
from s714_handoff import raw_team
from s716_inbox import make_report, projections, register_report, request, status
from test_revision_inspection import snapshot


def setup(p, engine, root):
    repo, proof, _changes, merge, parents = make_report(root, engine)
    register_report(p, proof)
    batch = proof['id']
    binding = dict(repo_id=808, target_ref=MAIN, local_pr=10, remote_pr=201)
    digest = status(p, batch)[2]['report_sha256']
    bound = p.call('team', request(p, 'bind_pr', id=batch, report_sha256=digest,
                                   binding=binding, reason='isolated receipt fixture'))['result']
    key = bound['binding']
    assert projections(p, batch) == {key: bound}
    assert bound['state'] == 'bound' and bound['deliveries'] == 0
    base, head = parents
    scope = {name: binding[name] for name in ('repo_id', 'target_ref', 'remote_pr')}
    opened = dict(delivery=700, **scope, base=base, head=head, merge=None, merge_parents=[])
    merged = dict(opened, delivery=701, merge=merge, merge_parents=parents)
    return repo, proof, binding, key, opened, merged


def expected_receipt(p, original, *, found, accepted):
    result = p.call('team', dict(area='receipt_query', body=original))['result']
    assert result == dict(request=original['request'], found=found, accepted=accepted)
    return result


def wait_observed(p, batch, key, deliveries):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        row = projections(p, batch)[key]
        if row['deliveries'] == deliveries:
            return row
        time.sleep(.1)
    raise AssertionError('original delivery did not reach the expected projection')


def crossed_replies(p, batch, root, observed):
    directory = root / 'crossed-receipts'
    directory.mkdir()
    instance = 'isolated-pr-crossed-replies'
    attempts, queries, originals = [], [], []
    before = status(p, batch)

    def query(envelope):
        original = envelope['body']
        assert envelope == dict(area='receipt_query', body=original)
        queries.append(original)
        result = p.call('team', envelope)
        assert result == dict(ok=True, result=dict(request=original['request'], found=False, accepted=None))
        return 200, result

    for delivery, (previous, reply) in zip((807, 808), observed, strict=True):
        body = previous['body']
        original = dict(previous, request=str(uuid4()), body=dict(body, event=dict(body['event'], delivery=delivery)))
        originals.append(original)

        def crossed(envelope):
            assert envelope == original
            attempts.append(envelope)
            return reply

        # The transport delivers a genuine response for a different request.
        # Its card or error by itself still looks valid for this envelope.
        assert pr_receipt.sent(*reply, original['body']) == ('confirmed' if reply[0] == 200 else 'rejected')
        assert pr_receipt.confirm(directory, instance, original, query=query, send=crossed) == 'pending'

    assert attempts == queries == originals
    pending = dict(total=2, confirmed=0, rejected=0, pending=2,
                   pending_ids=[dict(repo_id=original['body']['event']['repo_id'],
                                     delivery=original['body']['event']['delivery']) for original in originals])
    assert pr_receipt.summary(directory, instance) == pending
    assert pr_receipt.sweep(directory, instance, originals, query=query) == pending
    assert attempts == originals and queries == originals * 2
    assert status(p, batch) == before


def checkpoint_drift(p, batch, repo, root, accepted, denied):
    instance = 'isolated-pr-checkpoint-drift'
    originals = [accepted, denied]
    original_wire = pr_receipt.wire(originals)
    before = status(p, batch)
    active = p.path / 'ledger' / 'active'
    head = active.read_bytes()
    git_before = snapshot(repo, root / 'source')

    def slot(original):
        event = original['body']['event']
        return f"{event['repo_id']}/{event['delivery']}"

    rows = {slot(original): dict(request=original['request'], state='pending',
                                envelope_sha256=sha256(pr_receipt.envelope(original)).hexdigest())
            for original in originals}
    initial = dict(version=1, instance_sha256=sha256(instance.encode()).hexdigest(), receipts=rows)
    updated = dict(rows)
    rejected_slot = slot(denied)
    updated[rejected_slot] = dict(rows[rejected_slot], state='rejected')
    preserved = pr_receipt.wire(dict(initial, receipts=updated))

    for operation in ('confirm', 'sweep'):
        directory = root / f'drift-{operation}' / 'receipts'
        directory.mkdir(parents=True)
        checkpoint = directory / pr_receipt.CHECKPOINT
        lock = directory / pr_receipt.LOCK
        checkpoint.write_bytes(pr_receipt.wire(initial))
        lock.write_bytes(b'1')
        lookups = []
        sends = []

        def denied_send(original):
            sends.append(original)
            raise AssertionError('checkpoint drift attempted an observe POST')

        def drift_after_lookup(envelope):
            lookups.append(envelope)
            assert envelope == dict(area='receipt_query', body=accepted)
            result = p.call('team', envelope)
            assert result == dict(ok=True, result=dict(request=accepted['request'], found=True, accepted=True))
            # A concurrent local update settles the other original while the
            # exact read for the first original is still returning.
            checkpoint.write_bytes(preserved)
            return 200, result

        try:
            if operation == 'confirm':
                pr_receipt.confirm(directory, instance, accepted, query=drift_after_lookup, send=denied_send)
            else:
                pr_receipt.sweep(directory, instance, originals, query=drift_after_lookup)
        except ValueError:
            pass
        else:
            raise AssertionError(f'{operation} accepted a changed PR checkpoint')
        assert lookups == [dict(area='receipt_query', body=accepted)] and not sends
        assert {path.name: path.read_bytes() for path in directory.iterdir()} == {
            pr_receipt.CHECKPOINT: preserved, pr_receipt.LOCK: b'1',
        }
        assert status(p, batch) == before and active.read_bytes() == head

    assert pr_receipt.wire(originals) == original_wire and snapshot(repo, root / 'source') == git_before


def exercise(p, engine, root):
    repo, proof, binding, key, opened, merged = setup(p, engine, root)
    batch = proof['id']
    baseline = status(p, batch)
    directory = root / 'local-receipts'
    directory.mkdir()
    instance = 'isolated-pr-confirmation-pilot'
    token_a = p.token
    wire_sends = []
    wire_replies = {}
    confirmed_queries = []

    def lost_response(original):
        wire_sends.append(original)
        raw_team(p, original, disconnect=True)
        raise RemoteDisconnected('fixture discards the original response')

    def unavailable_query(_):
        raise OSError('fixture loses access to the query endpoint')

    def query(envelope):
        assert envelope.keys() == {'area', 'body'} and envelope['area'] == 'receipt_query'
        confirmed_queries.append(envelope['body'])
        return 200, p.call('team', envelope)

    def no_send(_):
        raise AssertionError('receipt check attempted an observe POST')

    original = request(p, 'observe_pr', binding=key, event=opened)
    assert pr_receipt.confirm(directory, instance, original, query=unavailable_query,
                              send=lost_response) == 'pending'
    assert wire_sends == [original]
    row = wait_observed(p, batch, key, 1)
    cli = observe(engine, repo, dict(proof, binding=binding, events=[opened]), 'disconnected observed event')
    assert {name: row[name] for name in cli} == cli
    expected_receipt(p, original, found=True, accepted=True)
    new_request = dict(original, request=str(uuid4()), expected=p.status()['team']['version'])
    ledger = status(p, batch)
    try:
        pr_receipt.confirm(directory, instance, new_request, query=query, send=no_send)
    except pr_receipt.ReceiptConflict:
        pass
    else:
        raise AssertionError('same delivery with a different request was accepted')
    assert confirmed_queries == [] and wire_sends == [original]
    expected_receipt(p, new_request, found=False, accepted=None)
    assert status(p, batch) == ledger

    process_a = p.p
    p.action('stop')
    assert process_a.wait(15) == 0
    p.start()
    assert p.p.pid != process_a.pid and p.token != token_a
    after_restart = status(p, batch)
    assert after_restart[1:] == ledger[1:] and projections(p, batch)[key] == row
    pending = {path.name: path.read_bytes() for path in directory.iterdir()}
    retained = directory.with_name('retained-local-receipts')
    directory.rename(retained)
    directory.mkdir()
    diverted = request(p, 'observe_pr', binding=key, event=dict(opened, delivery=809))
    try:
        pr_receipt.confirm(directory, instance, diverted, query=query, send=no_send)
    except ValueError:
        pass
    else:
        raise AssertionError('empty replacement receipt directory admitted another delivery')
    assert list(directory.iterdir()) == []
    assert {path.name: path.read_bytes() for path in retained.iterdir()} == pending
    assert confirmed_queries == [] and wire_sends == [original]
    expected_receipt(p, diverted, found=False, accepted=None)
    assert status(p, batch) == after_restart
    directory.rmdir()
    retained.rename(directory)
    assert pr_receipt.confirm(directory, instance, original, query=query, send=no_send) == 'confirmed'
    assert wire_sends == [original] and confirmed_queries == [original]
    assert status(p, batch) == after_restart

    def transmit(want):
        def send(envelope):
            wire_sends.append(envelope)
            reply = want, raw_team(p, envelope, want=want)
            wire_replies[envelope['request']] = reply
            return reply
        return send

    repeated_fact = request(p, 'observe_pr', binding=key, event=dict(opened, delivery=702))
    assert pr_receipt.confirm(directory, instance, repeated_fact, query=query,
                              send=transmit(200)) == 'confirmed'
    assert confirmed_queries == [original, repeated_fact]
    repeated_row = wait_observed(p, batch, key, 2)
    assert repeated_row['unique'] == row['unique'] == 1
    assert dict(repeated_row, deliveries=row['deliveries']) == row
    cli = observe(engine, repo, dict(proof, binding=binding,
                   events=[opened, repeated_fact['body']['event']]), 'same fact on another delivery')
    assert {name: repeated_row[name] for name in cli} == cli
    expected_receipt(p, repeated_fact, found=True, accepted=True)

    before_rejection = status(p, batch)
    mismatched = request(p, 'observe_pr', binding=key,
                         event=dict(opened, delivery=703, remote_pr=opened['remote_pr'] + 1))
    assert pr_receipt.confirm(directory, instance, mismatched, query=query,
                              send=transmit(409)) == 'rejected'
    assert confirmed_queries == [original, repeated_fact, mismatched]
    expected_receipt(p, mismatched, found=True, accepted=False)
    assert pr_receipt.confirm(directory, instance, mismatched, query=query, send=no_send) == 'rejected'
    assert wire_sends == [original, repeated_fact, mismatched]
    assert status(p, batch) == before_rejection

    attempts = []
    unseen = request(p, 'observe_pr', binding=key, event=merged)

    def fail_before_transmission(original):
        attempts.append(original)
        raise OSError('fixture fails before transmission')

    assert pr_receipt.confirm(directory, instance, unseen, query=query,
                              send=fail_before_transmission) == 'pending'
    assert pr_receipt.confirm(directory, instance, unseen, query=query, send=no_send) == 'pending'
    assert attempts == [unseen] and wire_sends == [original, repeated_fact, mismatched]
    assert confirmed_queries == [original, repeated_fact, mismatched, mismatched, unseen]
    expected_receipt(p, unseen, found=False, accepted=None)
    assert status(p, batch) == before_rejection and before_rejection[1] == baseline[1]
    local_record = (directory / 'pr-receipts.json').read_text(encoding='utf8')
    assert (directory / 'pr-receipts.lock').read_bytes() == b'2'
    checkpoint = json.loads(local_record)
    assert set(checkpoint) == {'version', 'instance_sha256', 'receipts'}
    assert checkpoint['version'] == 1 and checkpoint['instance_sha256'] == sha256(instance.encode()).hexdigest()
    rows = {}
    for envelope, state in [(original, 'confirmed'), (repeated_fact, 'confirmed'),
                            (mismatched, 'rejected'), (unseen, 'pending')]:
        event = envelope['body']['event']
        slot = f"{event['repo_id']}/{event['delivery']}"
        canonical = json.dumps(envelope, sort_keys=True, separators=(',', ':')).encode('ascii')
        rows[slot] = dict(request=envelope['request'], envelope_sha256=sha256(canonical).hexdigest(), state=state)
    assert checkpoint['receipts'] == rows
    for private in (p.access, token_a, p.token, instance, 'observe_pr', opened['head'], key):
        assert private not in local_record
    # Two new sends lose their responses: the actual merge is accepted and an
    # independently numbered, well-shaped event for the wrong PR is rejected.
    accepted = request(p, 'observe_pr', binding=key, event=dict(merged, delivery=704))
    assert pr_receipt.confirm(directory, instance, accepted, query=unavailable_query,
                              send=lost_response) == 'pending'
    final_row = wait_observed(p, batch, key, 3)
    assert final_row['state'] == 'merged' and final_row['merged'] == merged['merge'] and final_row['unique'] == 2
    # Freeze the rejecting envelope after the accepted event has changed the Office version.
    denied = request(p, 'observe_pr', binding=key,
                     event=dict(opened, delivery=705, remote_pr=opened['remote_pr'] + 1))
    assert denied['expected'] > accepted['expected']
    assert pr_receipt.confirm(directory, instance, denied, query=unavailable_query,
                              send=lost_response) == 'pending'
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        lookup = p.call('team', dict(area='receipt_query', body=denied))['result']
        if lookup['found']:
            assert lookup['accepted'] is False
            break
        time.sleep(.1)
    else:
        raise AssertionError('detached rejection not observed')
    tidy = [original, accepted, denied, unseen, mismatched]
    before_sweep = status(p, batch)
    expected_sends = [original, repeated_fact, mismatched, accepted, denied]
    assert wire_sends == expected_sends
    queried_before = len(confirmed_queries)

    class InterruptedSweep(Exception):
        pass

    def interrupt(envelope):
        if envelope['body'] == denied:
            raise InterruptedSweep
        return query(envelope)

    try:
        pr_receipt.sweep(directory, instance, tidy, query=interrupt)
    except InterruptedSweep:
        pass
    else:
        raise AssertionError('sweep interruption did not reach the second pending entry')
    assert confirmed_queries[queried_before:] == [accepted]
    assert pr_receipt.summary(directory, instance) == dict(
        total=6, confirmed=3, rejected=1, pending=2,
        pending_ids=[dict(repo_id=opened['repo_id'], delivery=event['delivery'])
                     for event in (merged, denied['body']['event'])],
    )
    assert status(p, batch) == before_sweep
    before_cold = p.p
    p.action('stop')
    assert before_cold.wait(15) == 0
    p.start()
    assert p.p.pid != before_cold.pid
    cold = status(p, batch)
    assert cold[1:] == before_sweep[1:]
    decision = pr_receipt.sweep(directory, instance, tidy, query=query)
    assert decision == pr_receipt.summary(directory, instance) == dict(
        total=6, confirmed=3, rejected=2, pending=1,
        pending_ids=[dict(repo_id=opened['repo_id'], delivery=merged['delivery'])],
    )
    assert confirmed_queries[queried_before:] == [accepted, denied, unseen]
    assert status(p, batch) == cold and projections(p, batch)[key] == final_row
    assert wire_sends == expected_sends
    crossed_replies(p, batch, root, [(item, wire_replies[item['request']]) for item in (repeated_fact, mismatched)])
    assert pr_receipt.summary(directory, instance) == decision
    checkpoint_drift(p, batch, repo, root, accepted, denied)
    assert pr_receipt.summary(directory, instance) == decision and wire_sends == expected_sends
    p.action('stop')
    assert p.p.wait(15) == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    args = parser.parse_args()
    if not __debug__ or not args.exe.is_absolute():
        parser.error('须启用断言并指定受信宿主绝对路径')
    try:
        exe = args.exe.resolve(strict=True)
        engine = exe.with_name('workflow-batch' + exe.suffix)
        assert exe.is_file() and engine.is_file()
        digest = sha256(exe.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory(prefix='workflow-s716-confirm-git-') as tmp:
            with trial(exe) as p:
                assert p.status()['build'] == digest[:12]
                exercise(p, engine, Path(tmp).resolve())
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.16b 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    print('S7.16b 通过 · 单次发送、断线后原回执查效与冷重开，无派发')
    print('S7.16d 通过 · 批量查效冷重开保留终态，不新增投递')
    print('S7.16e 通过 · 首次原信封复核拒绝串回的 200 和 409，无重发')
    print('S7.16l 通过 · 查效期间检查点漂移拒写，保留原件并停止查效，无重发')
    print('S7.16n 通过 · 收件目录换位拒绝重发，原址恢复只查原件')

    return 0


if __name__ == '__main__':
    sys.exit(main())
