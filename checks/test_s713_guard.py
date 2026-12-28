"""Offline guarded acceptance tests with a synthetic launcher and reports."""
import json
from pathlib import Path
import shutil
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import s713_guard as runner
import s713_next
import test_s713_next as fixture


VERSION = fixture.fixture.VERSION


class GuardedSuiteTests(unittest.TestCase):
    write = fixture.NextSuiteTests.write

    def setUp(self):
        fixture.NextSuiteTests.setUp(self)
        self.guard_dir = self.outside / 'guard'
        self.guard_dir.mkdir()
        self.forbidden = Mock(side_effect=AssertionError('existing intent must not be relaunched'))

    def guard(self, launch=None, *, directory=None, version=VERSION):
        return runner.guarded_suite(
            self.programs, self.reports, version=version,
            directory=self.guard_dir if directory is None else directory, launch=launch,
        )

    def emit_recovery(self, argv):
        output = Path(argv[argv.index('--report') + 1])
        self.assertEqual(output, self.guard_dir / 'report.json')
        self.assertEqual({file.name for file in self.guard_dir.iterdir()}, {'intent.json'})
        output.write_text(json.dumps(self.documents['recovery']), encoding='utf-8')
        return 0

    def test_complete_and_plan_do_not_write(self):
        self.assertEqual(self.guard(self.forbidden), dict(state='complete', suite=None, rerun=[]))
        self.forbidden.assert_not_called()
        self.assertEqual(list(self.guard_dir.iterdir()), [])
        self.reports['recovery'].unlink()
        self.assertEqual(self.guard(), dict(state='ready', suite='recovery', rerun=['recovery']))
        self.assertEqual(list(self.guard_dir.iterdir()), [])

    def test_registered_launch_reentry_and_cold_confirmation(self):
        self.reports['recovery'].unlink()

        def launch(argv):
            self.assertEqual(self.guard(self.forbidden), dict(state='pending', suite='recovery'))
            return self.emit_recovery(argv)

        callback = Mock(side_effect=launch)
        expected = dict(state='advanced', suite='recovery', rerun=[])
        self.assertEqual(self.guard(callback), expected)
        callback.assert_called_once()
        saved = {file.name: file.read_bytes() for file in self.guard_dir.iterdir()}
        self.assertEqual(set(saved), {'intent.json', 'report.json', 'finished.json'})
        self.assertEqual(self.guard(self.forbidden), expected)
        self.assertEqual({file.name: file.read_bytes() for file in self.guard_dir.iterdir()}, saved)
        self.forbidden.assert_not_called()

    def test_failed_callback_with_report_is_pending_and_never_relaunched(self):
        self.reports['recovery'].unlink()
        for mode in ('exception', 'nonzero'):
            with self.subTest(mode=mode):
                self.guard_dir = self.outside / mode
                self.guard_dir.mkdir()

                def launch(argv):
                    self.emit_recovery(argv)
                    if mode == 'exception':
                        raise RuntimeError('fixture lost callback response')
                    return 1

                callback = Mock(side_effect=launch)
                with self.assertRaises(RuntimeError if mode == 'exception' else ValueError):
                    self.guard(callback)
                callback.assert_called_once()
                self.assertEqual({file.name for file in self.guard_dir.iterdir()}, {'intent.json', 'report.json'})
                self.assertEqual(self.guard(self.forbidden), dict(state='pending', suite='recovery'))
                self.forbidden.assert_not_called()

    def test_wrong_replacement_report_is_not_confirmed(self):
        self.reports['recovery'].unlink()

        def launch(argv):
            self.emit_recovery(argv)
            (self.guard_dir / 'report.json').write_text(json.dumps(self.documents['repair']), encoding='utf-8')
            return 0

        callback = Mock(side_effect=launch)
        with self.assertRaises(ValueError):
            self.guard(callback)
        callback.assert_called_once()
        self.assertFalse((self.guard_dir / 'finished.json').exists())
        self.assertEqual(self.guard(self.forbidden), dict(state='pending', suite='recovery'))
        self.forbidden.assert_not_called()

    def test_existing_success_refuses_tampered_records_and_directory_move(self):
        self.reports['recovery'].unlink()
        self.guard(Mock(side_effect=self.emit_recovery))
        for name in ('intent.json', 'report.json', 'finished.json'):
            with self.subTest(name=name):
                record = self.guard_dir / name
                original = record.read_bytes()
                record.write_bytes(b'{')
                try:
                    with self.assertRaises(ValueError):
                        self.guard(self.forbidden)
                finally:
                    record.write_bytes(original)
        copied = self.guard_dir.with_name('copied')
        shutil.copytree(self.guard_dir, copied)
        with self.assertRaises(ValueError):
            self.guard(self.forbidden, directory=copied)
        moved = self.guard_dir.rename(self.guard_dir.with_name('moved'))
        try:
            with self.assertRaises(ValueError):
                self.guard(self.forbidden, directory=moved)
        finally:
            moved.rename(self.guard_dir)
        with self.assertRaises(ValueError):
            self.guard(self.forbidden, version='5.51.4')
        self.forbidden.assert_not_called()

    def test_callback_cannot_change_another_group_and_confirm(self):
        self.reports['recovery'].unlink()

        def launch(argv):
            self.emit_recovery(argv)
            self.write('replay', dict(self.documents['replay'], seconds=2))
            return 0

        callback = Mock(side_effect=launch)
        with self.assertRaises(ValueError):
            self.guard(callback)
        callback.assert_called_once()
        self.assertFalse((self.guard_dir / 'finished.json').exists())
        with self.assertRaises(ValueError):
            self.guard(self.forbidden)
        self.forbidden.assert_not_called()

    def test_unregistered_next_suite_can_launch_same_group_twice(self):
        self.reports['recovery'].unlink()

        def launch(argv):
            output = Path(argv[argv.index('--report') + 1])
            output.write_text(json.dumps(self.documents['recovery']), encoding='utf-8')
            return 0

        callback = Mock(side_effect=launch)
        for number in (1, 2):
            result = s713_next.next_suite(
                self.programs, self.reports, version=VERSION,
                destination=self.outside / f'unguarded-{number}.json', launch=callback,
            )
            self.assertEqual(result, dict(state='advanced', suite='recovery', rerun=[]))
        self.assertEqual(callback.call_count, 2)
        self.assertFalse(self.reports['recovery'].exists())


if __name__ == '__main__':
    unittest.main()
