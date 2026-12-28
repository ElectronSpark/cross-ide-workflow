"""隔离备份保留回归。python -I -B -X utf8 checks/retention_pilot.py WORKFLOW_EXE"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from verify_snapshot import verify


def snapshots(root):
    return sorted(int(path.name.removeprefix('snapshot-')) for path in root.glob('snapshot-*'))


def receipt_stamp(path):
    return path.read_bytes(), path.stat().st_mtime_ns


def offline(p, op):
    result = subprocess.run([p.exe, op, p.path], capture_output=True, check=True, timeout=20)
    return json.loads(result.stdout)


def check(p, binary_digest):
    state = p.status()
    assert state['mode'] == 'pilot' and state['pid'] == p.p.pid
    assert state['build'] == binary_digest[:12] and state['items'] == []
    root = p.path / 'backups'
    assert not snapshots(root) and state['last_backup'] is None
    (p.path / 'backup-retention.json').write_text('{"max_snapshots":3}', encoding='ascii')

    requests, revisions, receipts = [], [], {}
    for _ in range(5):
        request = str(uuid4())
        payload = dict(op='backup', request=request)
        assert p.call('command', payload)['ok']
        receipt = root / f'receipt-{request}'
        receipts[receipt] = receipt_stamp(receipt)
        name, _ = receipts[receipt][0].decode('ascii').split(' ', 1)
        revision = int(name.removeprefix('snapshot-'))
        assert not revisions or revision > revisions[-1]
        requests.append(payload)
        revisions.append(revision)
        assert p.status()['last_backup'] == name
        assert verify(p.path, revision, receipt=request)['receipt_checked']
        assert snapshots(root) == revisions[-3:]

    before = p.status()
    for payload in requests[:2]:
        assert p.call('command', payload, want=409)['error']
    assert p.call('command', requests[-1])['ok']
    after = p.status()
    assert after['revision'] == before['revision'] and after['last_backup'] == before['last_backup']
    assert snapshots(root) == revisions[-3:]
    assert {path: receipt_stamp(path) for path in root.glob('receipt-*')} == receipts

    p.action('stop')
    assert p.p.wait(20) == 0
    status = offline(p, 'status')
    head = status['head']
    assert status['tasks'] == 0 and head > revisions[-1]
    kept = [*revisions[-2:], head]
    assert snapshots(root) == kept
    assert verify(p.path, head, offline_tip=True)['offline_tip_checked']
    for revision, payload in zip(revisions[-2:], requests[-2:]):
        assert verify(p.path, revision, receipt=payload['request'])['receipt_checked']

    preview = offline(p, 'preview-retention')
    assert preview['max_snapshots'] == 3 and preview['kept'] == kept[::-1]
    assert preview['eligible'] == preview['removed'] == preview['problems'] == []
    assert preview['deferred'] == 0 and offline(p, 'status') == status
    assert snapshots(root) == kept
    assert {path: receipt_stamp(path) for path in root.glob('receipt-*')} == receipts
    assert not any((p.path / 'runs').iterdir())
    print('retention pilot: 5 API backups, latest 3 retained through stop, 5 receipts preserved')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    exe = parser.parse_args().exe.resolve(strict=True)
    binary_digest = sha256(exe.read_bytes()).hexdigest()
    print('host', binary_digest, flush=True)
    with trial(exe) as pilot:
        check(pilot, binary_digest)
