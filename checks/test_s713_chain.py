"""Offline chain tests with independent temporary acceptance evidence."""
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

import s713_chain as runner
import test_s713_next as fixture

VERSION = fixture.fixture.VERSION
GROUPS = runner.GROUPS


class AcceptanceChainTests(unittest.TestCase):
    write = fixture.NextSuiteTests.write

    def setUp(self):
        fixture.NextSuiteTests.setUp(self)
        self.dirs = {group: self.outside / group for group in GROUPS}
        for directory in self.dirs.values():
            directory.mkdir()
        self.forbidden = Mock(side_effect=AssertionError('unexpected launch'))

    def chain(self, launch=None):
        return runner.resume_chain(self.programs, self.reports, version=VERSION,
                                   directories=self.dirs, launch=launch)

    def emit(self, expected):
        def launch(argv):
            group = argv[argv.index('--suite') + 1]
            target = Path(argv[argv.index('--report') + 1])
            self.assertEqual(group, expected)
            self.assertEqual(target, self.dirs[group] / 'report.json')
            self.assertEqual({entry.name for entry in target.parent.iterdir()}, {'intent.json'})
            target.write_text(json.dumps(self.documents[group]), encoding='utf8')
            return 0
        return Mock(side_effect=launch)

    def test_cold_chain_advances_one_group_at_a_time_then_stays_complete(self):
        for report in self.reports.values():
            report.unlink()
        for index, group in enumerate(GROUPS):
            self.assertEqual(self.chain(), dict(state='ready', suite=group, rerun=list(GROUPS[index:])))
            callback = self.emit(group)
            self.assertEqual(self.chain(callback),
                             dict(state='advanced', suite=group, rerun=list(GROUPS[index + 1:])))
            callback.assert_called_once()
            self.assertTrue(all(not list(self.dirs[item].iterdir()) for item in GROUPS[index + 1:]))
        complete = dict(state='complete', suite=None, rerun=[])
        self.assertEqual(self.chain(self.forbidden), complete)
        self.assertEqual(self.chain(self.forbidden), complete)
        self.forbidden.assert_not_called()
        self.assertTrue(all(not report.exists() for report in self.reports.values()))

    def test_partially_stale_chain_skips_valid_groups(self):
        self.reports['repair'].unlink()
        callback = self.emit('repair')
        self.assertEqual(self.chain(callback), dict(state='advanced', suite='repair', rerun=[]))
        callback.assert_called_once()
        self.assertEqual(self.chain(self.forbidden), dict(state='complete', suite=None, rerun=[]))
        self.forbidden.assert_not_called()
        self.assertFalse(list(self.dirs['recovery'].iterdir()))
        self.assertFalse(list(self.dirs['replay'].iterdir()))

    def test_lost_callback_with_report_stays_pending_and_rejects_later_receipt(self):
        for group in ('recovery', 'repair'):
            self.reports[group].unlink()

        def interrupted(argv):
            self.emit('recovery')(argv)
            raise RuntimeError('interrupted')

        with self.assertRaises(RuntimeError):
            self.chain(interrupted)
        self.assertEqual(self.chain(self.forbidden), dict(state='pending', suite='recovery'))
        self.assertEqual(self.chain(self.forbidden), dict(state='pending', suite='recovery'))
        (self.dirs['repair'] / 'intent.json').write_bytes(b'{}')
        with self.assertRaises(ValueError):
            self.chain(self.forbidden)
        self.forbidden.assert_not_called()

    def test_orphan_alias_nested_missing_and_unknown_path_never_launch(self):
        self.reports['recovery'].unlink()
        orphan = self.dirs['replay'] / 'intent.json'
        orphan.write_bytes(b'{}')
        with self.assertRaises(ValueError):
            self.chain(self.forbidden)
        orphan.unlink()
        unknown = self.dirs['replay'] / 'other'
        unknown.write_bytes(b'keep')
        with self.assertRaises(ValueError):
            self.chain(self.forbidden)
        self.assertEqual(unknown.read_bytes(), b'keep')
        unknown.unlink()
        original = self.dirs['replay']
        nested = self.dirs['repair'] / 'nested'
        nested.mkdir()
        for path in (self.dirs['repair'], nested, original / 'missing'):
            with self.subTest(path=path.name), self.assertRaises((ValueError, OSError)):
                self.dirs['replay'] = path
                self.chain(self.forbidden)
        self.forbidden.assert_not_called()


    def test_completed_prefix_cannot_authorize_next_group_after_script_drift(self):
        self.reports['recovery'].unlink()
        self.reports['repair'].unlink()
        self.assertEqual(self.chain(self.emit('recovery'))['state'], 'advanced')
        guarded = runner.guard.guarded_suite

        def change_after_read(*args, **kwargs):
            result = guarded(*args, **kwargs)
            if kwargs['directory'] == self.dirs['recovery']:
                script = self.checks / 's713_backend.py'
                script.write_bytes(script.read_bytes() + b'# changed between groups\n')
            return result

        with patch.object(runner.guard, 'guarded_suite', side_effect=change_after_read):
            with self.assertRaises(ValueError):
                self.chain(self.forbidden)
        self.forbidden.assert_not_called()
        self.assertFalse(list(self.dirs['repair'].iterdir()))

if __name__ == '__main__':
    unittest.main()
