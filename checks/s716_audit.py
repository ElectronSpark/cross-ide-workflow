"""Audit an explicitly synthetic historical v1 checkpoint on a local Pilot."""
import argparse
import re
from hashlib import sha256
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_receipt
from pr_audit import audit
from s4_web import trial
from s714_handoff import raw_team
from s716_inbox import projections, request, status
from s716_receipt import expected_receipt, setup
from test_revision_inspection import snapshot


def exercise(p, engine, root):
    repo, proof, binding, key, opened, merged = setup(p, engine, root)
    batch = proof['id']
    git_before = snapshot(repo, root / 'source')
    before = status(p, batch)

    def original(event):
        return request(p, 'observe_pr', binding=key, event=event)

    good = original(opened)
    raw_team(p, good, want=200)
    bad = original(dict(opened, delivery=702, remote_pr=binding['remote_pr'] + 1))
    raw_team(p, bad, want=409)
    pending = original(merged)
    raw_team(p, pending, want=200)
    unseen = original(dict(opened, delivery=703))
    cases = [
        (good, 'confirmed', True, True, 'matched'),
        (bad, 'confirmed', True, False, 'conflict'),
        (pending, 'pending', True, True, 'reconcile'),
        (unseen, 'confirmed', False, None, 'unverified'),
    ]
    directory = root / 'synthetic-history'
    directory.mkdir()
    instance = 'synthetic-v1-audit-fixture'
    checkpoint = directory / pr_receipt.CHECKPOINT
    lock = directory / pr_receipt.LOCK
    # Build the historical defect as test data. These marks are deliberately
    # independent of the three real server outcomes above.
    rows = {}
    for message, saved, found, accepted, _ in cases:
        event = message['body']['event']
        rows[f"{event['repo_id']}/{event['delivery']}"] = dict(
            request=message['request'], envelope_sha256=sha256(pr_receipt.envelope(message)).hexdigest(),
            state=saved,
        )
        expected_receipt(p, message, found=found, accepted=accepted)
    checkpoint.write_bytes(pr_receipt.wire(dict(
        version=1, instance_sha256=sha256(instance.encode()).hexdigest(), receipts=rows,
    )))
    lock.write_bytes(b'1')
    local_before = {path.name: path.read_bytes() for path in directory.iterdir()}
    row = projections(p, batch)[key]
    assert row['state'] == 'merged' and row['deliveries'] == 2 and row['unique'] == 2
    previous = status(p, batch)
    assert before[1] == previous[1]
    first = p.p
    p.action('stop')
    assert first.wait(15) == 0
    p.start()
    assert p.p.pid != first.pid and status(p, batch)[1:] == previous[1:]

    def waterline():
        team = p.status()['team']
        return status(p, batch), team['version'], team['gateway']['codex'], team['command_center']['audit']

    ledger_before = waterline()
    originals = [case[0] for case in cases]
    inputs_before = pr_receipt.wire(originals)
    queries = []

    def query(wrapper):
        assert wrapper == dict(area='receipt_query', body=originals[len(queries)])
        queries.append(pr_receipt.wire(wrapper['body']))
        return 200, p.call('team', wrapper)

    result = audit(directory, instance, originals, query=query)
    assert result == [
        dict(repo_id=binding['repo_id'], delivery=message['body']['event']['delivery'],
             state=saved, conclusion=decision)
        for message, saved, _, _, decision in cases
    ]
    assert queries == [pr_receipt.wire(message) for message in originals]
    assert pr_receipt.wire(originals) == inputs_before
    for message, _, found, accepted, _ in cases:
        expected_receipt(p, message, found=found, accepted=accepted)
    # A second historical checkpoint uses the accepted request number with
    # different content. The server must reject that exact lookup.
    alternate = dict(unseen, request=good['request'])
    second = root / 'synthetic-history-conflict'
    second.mkdir()
    second_rows = {}
    for message, saved in ((alternate, 'confirmed'), (pending, 'rejected')):
        event = message['body']['event']
        second_rows[f"{event['repo_id']}/{event['delivery']}"] = dict(
            request=message['request'], envelope_sha256=sha256(pr_receipt.envelope(message)).hexdigest(),
            state=saved,
        )
    (second / pr_receipt.CHECKPOINT).write_bytes(pr_receipt.wire(dict(
        version=1, instance_sha256=sha256(instance.encode()).hexdigest(), receipts=second_rows,
    )))
    (second / pr_receipt.LOCK).write_bytes(b'1')
    second_before = {path.name: path.read_bytes() for path in second.iterdir()}
    second_inputs = [alternate, pending]
    second_wire = pr_receipt.wire(second_inputs)
    looked_up = []

    def second_query(wrapper):
        index = len(looked_up)
        assert wrapper == dict(area='receipt_query', body=second_inputs[index])
        want = (409, 200)[index]
        response = raw_team(p, wrapper, want=want)
        looked_up.append(want)
        return want, response

    assert audit(second, instance, second_inputs, query=second_query) == [
        dict(repo_id=binding['repo_id'], delivery=703, state='confirmed', conclusion='unverified'),
        dict(repo_id=binding['repo_id'], delivery=701, state='rejected', conclusion='conflict'),
    ]
    assert looked_up == [409, 200]
    assert pr_receipt.wire(second_inputs) == second_wire
    assert {path.name: path.read_bytes() for path in second.iterdir()} == second_before
    assert waterline() == ledger_before
    assert snapshot(repo, root / 'source') == git_before
    assert {path.name: path.read_bytes() for path in directory.iterdir()} == local_before
    p.action('stop')
    assert p.p.wait(15) == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', type=Path)
    parser.add_argument('--expected-version', default='5.50.0')
    args = parser.parse_args()
    if (not __debug__ or not args.host.is_absolute()
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version)):
        parser.error('须启用断言并指定受信宿主绝对路径')
    try:
        host = args.host.resolve(strict=True)
        engine = host.with_name('workflow-batch' + host.suffix)
        programs = {path: sha256(path.read_bytes()).hexdigest() for path in (host, engine)}
        with TemporaryDirectory(prefix='workflow-s716-audit-') as tmp, trial(host) as p:
            state = p.status()
            assert state['build'] == programs[host][:12] and state['version'] == args.expected_version
            exercise(p, engine, Path(tmp).resolve())
        assert all(sha256(path.read_bytes()).hexdigest() == digest for path, digest in programs.items())
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.16f 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    print('S7.16f 通过 · 历史回执逐条只读核对，无重发')
    return 0


if __name__ == '__main__':
    sys.exit(main())
