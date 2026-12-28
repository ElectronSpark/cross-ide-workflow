"""python -I -B checks/rolling_delivery_test.py. Uses only generated local fixtures."""
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rolling_delivery as delivery


def fixture(key, broken=False):
    # Fixtures implement only the finite test protocol. They have no host access.
    probes = {
        'overlap': [(['0', '4', '1', '3'], 0, '2'), (['0', '4', '4', '6'], 1, '0'),
                    (['0', '4', '3', '6'], 0, '1')],
        'coverage': [(['A,B', 'A'], 1, 'B'), (['A,B', 'A,B'], 0, 'PASS')],
    }
    rows = list(delivery.cases(key)) + probes[key]
    if broken:
        rows.pop()
    program = ['#[test] fn smoke() { assert_eq!(1+1,2); }',
               'fn main() { let args = std::env::args().skip(1).collect::<Vec<_>>();']
    for args, code, output in rows:
        if args:
            guard = 'args == ' + json.dumps(args, ensure_ascii=False)
        else:
            guard = 'args.is_empty()'
        program.append(f'if {guard} {{ println!("{output or ""}"); std::process::exit({code}); }}')
    program.append('std::process::exit(10); }')
    return '\n'.join(program).encode()


class Verification(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / 'batch'
        (self.root / 'checks').mkdir(parents=True)
        self.approvals = Path(tmp.name) / 'approval.json'
        self.entries = {}

    def add(self, key, op, broken=False):
        data = fixture(key, broken)
        (self.root / 'checks' / f'rolling_{key}.rs').write_bytes(data)
        self.entries[key] = dict(ticket=1 + delivery.KEYS.index(key), operation=op,
                                 baseline='b' * 40, sha256=delivery.digest(data),
                                 review='PASS', receipt_sha256='c' * 64)

    def invoke(self, expected):
        self.approvals.write_text(json.dumps(self.entries), encoding='utf-8-sig')
        child = subprocess.run([sys.executable, '-I', '-B', delivery.__file__,
                                '--root', self.root, '--approvals', self.approvals],
                               capture_output=True, timeout=150)
        self.assertEqual(child.returncode, expected, (child.stdout, child.stderr))

    def test_approvals_checked_before_any_build(self):
        self.add('coverage', 1)
        self.add('overlap', 2)
        for key, value in [('operation', 1), ('sha256', '0' * 64), ('ticket', True),
                           ('receipt_sha256', ''), ('review', 'RETURN'), ('baseline', ''),
                           ('baseline', 'a' * 40)]:
            self.add('overlap', 2)
            self.entries['overlap'][key] = value
            self.invoke(2)
        self.assertFalse(list((self.root / 'delivery').glob('*/approval.json')))
        self.assertRaises(ValueError, delivery.unique, [('x', 1), ('x', 2)])

    def test_clock_reversals(self):
        def segment(start, end):
            return dict(start_ms=start, end_ms=end, start_monotonic_ns=start*1000000,
                        end_monotonic_ns=end*1000000)
        report = dict(segment(100, 500), stages=[segment(120, 200), segment(200, 300)])
        delivery.check_clock(report)
        report['stages'].reverse()
        self.assertRaises(ValueError, delivery.check_clock, report)
        report['stages'].reverse()
        report['end_ms'] += 100
        self.assertRaises(ValueError, delivery.check_clock, report)

    def test_cross_failure_revision_and_reopen(self):
        self.add('overlap', 2)
        self.invoke(0)
        self.add('coverage', 4, broken=True)
        self.invoke(1)
        store = self.root / 'delivery'
        old = store / 'pair-2-4' / 'result.json'
        self.assertEqual(delivery.load(old)['stages'][-1]['code'], 10)
        prior = self.entries['coverage'].copy()
        self.entries['coverage']['receipt_sha256'] = 'd' * 64
        self.invoke(2)
        self.entries['coverage'] = prior
        self.invoke(1)
        self.add('coverage', 6)
        self.invoke(0)
        self.invoke(0)
        pair = store / 'pair-2-6' / 'result.json'
        original = delivery.load(pair)
        for field in ('verifier_sha256', 'platform', 'artifacts', 'argv'):
            edited = delivery.load(pair)
            if field == 'argv':
                edited['stages'][0]['argv'][1] = '99'
            else:
                edited[field] = 'changed'
            delivery.save(pair, edited)
            self.invoke(2)
            delivery.save(pair, original)
        revised = list(delivery.cases('overlap'))
        revised[-1] = (['x'], 2, None)
        with patch.object(delivery, 'cases', return_value=revised):
            self.assertRaises(ValueError, delivery.check, self.root, self.approvals)
        self.assertFalse(delivery.load(old)['passed'])
        self.assertEqual(len(list(store.glob('*/result.json'))), 5)
        for path in store.glob('*/result.json'):
            report = delivery.load(path)
            self.assertGreater(report['end_ms'], report['start_ms'])
            self.assertEqual(len(list(path.parent.glob('*/started.json'))), 1)
        self.add('coverage', 4, broken=True)
        self.invoke(2)

    def test_revoke_during_compile_and_missing_outcome(self):
        self.add('overlap', 1)
        (self.root / 'delivery').mkdir()
        delivery.save(self.approvals, self.entries)
        execute = delivery.execute

        def revoke(*args, **kwargs):
            stdout = execute(*args, **kwargs)
            if args[2] == 'build-tests':
                delivery.save(self.approvals, {})
            return stdout

        with patch.object(delivery, 'execute', revoke):
            self.assertRaises(ValueError, delivery.check, self.root, self.approvals)
        path = self.root / 'delivery' / '1' / 'result.json'
        self.assertFalse(delivery.load(path)['passed'])
        self.assertTrue(delivery.load(path)['blocked'])
        path.rename(path.with_suffix('.lost'))
        self.invoke(2)
        self.assertEqual(len(list(path.parent.glob('*/started.json'))), 1)

    def test_input_changes_on_last_probe(self):
        self.add('overlap', 1)
        self.add('coverage', 2)
        (self.root / 'delivery').mkdir()
        delivery.save(self.approvals, self.entries)
        execute = delivery.execute

        def change(*args, **kwargs):
            stdout = execute(*args, **kwargs)
            if args[2] == 'complete':
                (self.root / 'checks' / 'rolling_coverage.rs').write_bytes(b'changed')
            return stdout

        with patch.object(delivery, 'execute', change):
            self.assertRaises(ValueError, delivery.check, self.root, self.approvals)
        pair = self.root / 'delivery' / 'pair-1-2' / 'result.json'
        self.assertFalse(delivery.load(pair)['passed'])
        self.assertEqual(delivery.load(pair)['stages'][-1]['stage'], 'complete')

    def test_replaced_cli_before_pair(self):
        self.add('overlap', 1)
        self.add('coverage', 2)
        store = self.root / 'delivery'
        store.mkdir()
        delivery.save(self.approvals, self.entries)
        original = delivery.run_once

        def swap(folder, *args):
            if folder.name == 'pair-1-2':
                path = next((store / '1').glob('*/cli.exe'))
                path.write_bytes(b'replaced')
            return original(folder, *args)

        with patch.object(delivery, 'run_once', swap):
            with self.assertRaisesRegex(ValueError, 'combination artifact changed'):
                delivery.check(self.root, self.approvals)
        for op in ('1', '2'):
            self.assertTrue(delivery.load(store / op / 'result.json')['passed'])
        self.assertFalse((store / 'pair-1-2' / 'result.json').exists())

    def test_wait_lock_reopen_and_evidence_loss(self):
        command = [sys.executable, '-I', '-B', delivery.__file__,
                   '--root', self.root, '--approvals', self.approvals]
        store = self.root / 'delivery'
        with subprocess.Popen(command + ['--watch', '60'], stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as watcher:
            try:
                for _ in range(100):
                    if (store / 'writer.lock').exists():
                        break
                    time.sleep(.05)
                blocked = subprocess.run(command, capture_output=True, timeout=10)
                self.assertEqual(blocked.returncode, 2)
                self.assertNotIn(b'missing approval', blocked.stderr)
                self.add('overlap', 1)
                self.add('coverage', 2)
                delivery.save(self.approvals, self.entries)
                output = watcher.communicate(timeout=90)
                self.assertEqual(watcher.returncode, 0, output)
            finally:
                if watcher.poll() is None:
                    watcher.kill()
        path = store / '1' / 'result.json'
        report = delivery.load(path)
        report['stages'].pop()
        delivery.save(path, report)
        self.invoke(2)


if __name__ == '__main__':
    unittest.main()
