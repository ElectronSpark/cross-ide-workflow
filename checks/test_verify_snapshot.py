"""Small synthetic, isolated CLI checks. No host or live ledger is used."""
from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from uuid import uuid4


CHECK = Path(__file__).with_name('verify_snapshot.py')
PRIVATE = 'sentinel-never-print'


def encoded(value):
    return json.dumps(value, separators=(',', ':')).encode()


class SnapshotTest(unittest.TestCase):
    def setUp(self):
        temp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.root = temp / 'pilot'
        self.snapshot = self.root / 'backups' / 'snapshot-2'
        self.snapshot.mkdir(parents=True)
        self.ledger = self.root / 'ledger'
        self.ledger.mkdir()
        self.request = str(uuid4())
        self.receipt = self.snapshot.parent / ('receipt-' + self.request)
        config = encoded({'access': PRIVATE})
        (self.root / 'config.json').write_bytes(config)
        self.job = dict(id=1, group=1, attempt=2, run=7, state='done',
                        candidate=PRIVATE, review=PRIVATE)
        self.first = [['office', 'binding', list(sha256(config).digest())],
                      ['office', 'v1', list(encoded(dict(revision=1, paused=True, items=[self.job])))]]
        self.create()

    def create(self):
        lineage = bytes(range(16))
        digest = sha256(b'workflow-s2/v1' + lineage + b'workflow-35').digest()
        base = dict(revision=0, lineage=list(lineage), digest=list(digest))
        backup = dict(op='backup', request=self.request)
        office = dict(revision=2, paused=True, items=[self.job])
        last = [['web_requests', self.request, list(encoded(backup))],
                ['office', 'v1', list(encoded(office))]]
        entries = []
        for n, changes in enumerate((self.first, last), 1):
            raw = encoded(changes)
            digest = sha256(digest + n.to_bytes(8, 'big') + raw).digest()
            entries.append([n, raw.decode()])
        tip = dict(base, revision=2, digest=list(digest))
        head = encoded(tip)
        records = encoded(dict(base=base, entries=entries, tip=tip))
        (self.snapshot / 'head').write_bytes(head)
        (self.snapshot / 'records').write_bytes(records)
        fingerprint = sha256(sha256(head).digest() + sha256(records).digest()).hexdigest()
        self.receipt.write_bytes(f'snapshot-2 {fingerprint}'.encode())
        (self.ledger / 'identity').write_bytes(encoded(dict(project='workflow-35', lineage=list(lineage))))
        self.active = self.ledger / 'active'
        self.active.write_bytes(encoded(dict(head=tip, pending=None, generation=1)))

    def check_cli(self, *flags, ok=False):
        result = subprocess.run([sys.executable, '-I', '-B', CHECK, self.root, '2', *flags],
                                capture_output=True, text=True, timeout=15)
        self.assertNotIn(PRIVATE, result.stdout + result.stderr)
        self.assertNotIn(str(self.root), result.stdout + result.stderr)
        self.assertEqual(result.returncode, 0 if ok else 1, result.stderr)
        data = json.loads(result.stdout if ok else result.stderr)
        self.assertIs(data['ok'], ok)
        return data

    def test_receipt_cold_copy_and_redaction(self):
        copy = shutil.copytree(self.root, self.root.parent / 'copy')
        data = self.check_cli('--receipt', self.request, '--offline-tip', '--copy-root', copy, ok=True)
        self.assertEqual(data['items'], [dict(id=1, attempt=2, run=7, state='done')])
        self.assertTrue(data['copy_checked'] and data['receipt_checked'] and data['offline_tip_checked'])
        (copy / 'config.json').write_bytes(b'{}')
        self.check_cli('--copy-root', copy)

    def test_online_needs_no_ledger(self):
        self.ledger.rename(self.root / 'hidden')
        self.check_cli('--receipt', self.request, ok=True)
        self.check_cli('--offline-tip')

    def test_reject_modified_entry_and_gap(self):
        path = self.snapshot / 'records'
        data = json.loads(path.read_bytes())
        data['entries'][0][1] += ' '
        path.write_bytes(encoded(data))
        self.check_cli()
        data['entries'][0][0] = 0
        path.write_bytes(encoded(data))
        self.check_cli()

    def test_reject_changed_signature_even_with_valid_chain(self):
        self.job['run'] += 1
        self.create()
        self.check_cli('--receipt', self.request)

    def test_reject_changed_reviewer_or_binding(self):
        for field in ('reviewer', 'author', 'binding'):
            with self.subTest(field=field):
                self.job[field] = PRIVATE
                self.create()
                self.check_cli('--receipt', self.request)
                del self.job[field]

    def test_reject_disappearing_unsigned_job(self):
        extra = dict(id=2, state='queued', run=0, attempt=0)
        self.first[1][2] = list(encoded(dict(revision=1, paused=True, items=[self.job, extra])))
        self.create()
        self.check_cli('--receipt', self.request)

    def test_receipt_must_match_bytes_and_request(self):
        other = str(uuid4())
        self.receipt.rename(self.snapshot.parent / ('receipt-' + other))
        self.check_cli('--receipt', other)
        self.receipt.write_bytes(b'snapshot-2 wrong')
        self.check_cli('--receipt', self.request)
        self.check_cli('--receipt', '../' + PRIVATE)

    def test_pending_or_mismatched_tip(self):
        active = json.loads(self.active.read_bytes())
        active['pending'] = active['head']
        self.active.write_bytes(encoded(active))
        self.check_cli('--offline-tip')
        active['pending'] = None
        active['head']['revision'] += 1
        self.active.write_bytes(encoded(active))
        self.check_cli('--offline-tip')


if __name__ == '__main__':
    unittest.main()
