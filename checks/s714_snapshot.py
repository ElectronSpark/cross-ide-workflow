"""Snapshot and active-ledger observations shared by isolated checks."""
import json
import time
from types import SimpleNamespace
import uuid

from verify_snapshot import verify


def now():
    return time.time_ns() // 1_000_000


def active(p):
    data = json.loads((p.path / 'ledger' / 'active').read_bytes())
    assert data['pending'] is None
    return data


def snapshot(p, stop=False, receipt=None):
    if stop:
        p.action('stop')
        assert p.p.wait(20) == 0
        revision = active(p)['head']['revision']
    else:
        if receipt is None:
            receipt = str(uuid.uuid4())
            p.call('command', dict(op='backup', request=receipt))
        proof = p.path / 'backups' / ('receipt-' + receipt)
        revision = int(proof.read_text('ascii').split()[0].removeprefix('snapshot-'))
    captured = now()
    verify(p.path, revision, receipt=receipt, offline_tip=stop)
    raw = (p.path / 'backups' / f'snapshot-{revision}' / 'records').read_bytes()
    segment = json.loads(raw)
    assert active(p)['head'] == segment['tip']
    return SimpleNamespace(head=segment['tip'], seq=revision, captured=captured,
                           raw=raw, entries=segment['entries'])
