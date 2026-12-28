"""Cross-process PR checkpoint contention and recovery, without network or a host.

python -I -B -X utf8 checks/test_pr_process.py
"""
from contextlib import contextmanager
import json
from pathlib import Path
from queue import Queue
import secrets
import subprocess
import sys
from tempfile import TemporaryDirectory, gettempdir
from threading import Thread
import unittest
from unittest.mock import Mock

HERE = Path(__file__).resolve()
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE.parent))
import pr_receipt
from test_pr_receipt import INSTANCE, REQUEST, original, reply


PREFIX = 'pr-receipt-process-'
READY = b'pending-before-send\n'


def child():
    # The only child mode accepts no paths. It operates in the parent's
    # dedicated system-temp working directory after checking its challenge.
    root = Path.cwd().resolve(strict=True)
    if root.parent != Path(gettempdir()).resolve(strict=True) or not root.name.startswith(PREFIX):
        return 2
    proof = (root / 'child-challenge').read_bytes()
    if len(proof) != 32 or sys.stdin.buffer.read(32) != proof:
        return 2
    directory = root / 'observer'

    def send(payload):
        if payload != original():
            raise AssertionError('unexpected outgoing envelope')
        saved = json.loads((directory / pr_receipt.CHECKPOINT).read_bytes())
        entry = saved['receipts']['808/701']
        if entry['request'] != REQUEST or entry['state'] != 'pending':
            raise AssertionError('original not durable before send')
        sys.stdout.buffer.write(READY)
        sys.stdout.buffer.flush()
        # The parent terminates only this process. EOF also releases the
        # child if the parent exits unexpectedly.
        sys.stdin.buffer.read(1)
        raise AssertionError('child resumed instead of losing the response')

    query = Mock(side_effect=AssertionError('child queried instead of sending'))
    pr_receipt.confirm(directory, INSTANCE, original(), query=query, send=send)
    return 3


@contextmanager
def hold_child(root):
    challenge = secrets.token_bytes(32)
    (root / 'child-challenge').write_bytes(challenge)
    process = subprocess.Popen(
        [sys.executable, '-I', '-B', '-X', 'utf8', str(HERE), '--child'],
        cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )
    ready = Queue(maxsize=1)
    reader = Thread(target=lambda: ready.put(process.stdout.readline(len(READY) + 1)), daemon=True)
    try:
        reader.start()
        process.stdin.write(challenge)
        process.stdin.flush()
        if ready.get(timeout=10) != READY:
            raise AssertionError('child did not reach the durable send boundary')
        yield
    finally:
        try:
            if process.poll() is None:
                process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
        finally:
            process.stdin.close()
            process.stdout.close()
            if reader.ident is not None:
                reader.join(timeout=2)


class PrProcessTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory(prefix=PREFIX))).resolve()
        self.directory = self.root / 'observer'
        self.directory.mkdir()
        self.checkpoint = self.directory / pr_receipt.CHECKPOINT

    def test_interprocess_contention_and_interrupted_send_reconcile_without_resend(self):
        query = Mock(side_effect=AssertionError('query while another process owns the lock'))
        send = Mock(side_effect=AssertionError('second send'))
        with hold_child(self.root):
            pending = self.checkpoint.read_bytes()
            with self.assertRaises(pr_receipt.ReceiptBusy):
                pr_receipt.confirm(self.directory, INSTANCE, original(), query=query, send=send)
            sibling = self.root / 'sibling'
            sibling.mkdir()
            with self.assertRaises(ValueError):
                pr_receipt.confirm(sibling, INSTANCE, original(), query=query, send=send)
            self.assertEqual(list(sibling.iterdir()), [])
            query.assert_not_called()
            send.assert_not_called()
            self.assertEqual(self.checkpoint.read_bytes(), pending)

        retained = self.directory.with_name('retained')
        self.directory.rename(retained)
        self.directory.mkdir()
        with self.assertRaises(ValueError):
            pr_receipt.confirm(self.directory, INSTANCE, original(), query=query, send=send)
        self.assertEqual(list(self.directory.iterdir()), [])
        self.assertEqual((retained / pr_receipt.CHECKPOINT).read_bytes(), pending)
        query.assert_not_called()
        send.assert_not_called()
        self.directory.rmdir()
        retained.rename(self.directory)

        query.side_effect = None
        query.return_value = reply()
        self.assertEqual(pr_receipt.confirm(self.directory, INSTANCE, original(), query=query, send=send),
                         'confirmed')
        query.assert_called_once_with(dict(area='receipt_query', body=original()))
        send.assert_not_called()
        saved = json.loads(self.checkpoint.read_bytes())
        self.assertEqual(saved['receipts']['808/701']['state'], 'confirmed')

    def test_missing_pending_checkpoint_after_interruption_does_not_restart_send(self):
        with hold_child(self.root):
            self.assertTrue(self.checkpoint.is_file())
        self.checkpoint.unlink()
        self.assertEqual((self.directory / pr_receipt.LOCK).read_bytes(), b'2')
        query, send = Mock(), Mock()
        with self.assertRaises(ValueError):
            pr_receipt.confirm(self.directory, INSTANCE, original(), query=query, send=send)
        query.assert_not_called()
        send.assert_not_called()
        self.assertFalse(self.checkpoint.exists())


if __name__ == '__main__':
    if sys.argv[1:] == ['--child']:
        sys.exit(child())
    unittest.main()
