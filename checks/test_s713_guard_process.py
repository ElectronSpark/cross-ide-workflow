"""Terminate the guarded suite at synchronized boundaries in a disposable fixture."""
import json
import multiprocessing
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import Mock, patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import s713_guard as guard
import test_s713_next as fixture
from test_s713_set import VERSION


def guarded_child(pipe, cut, source, programs, reports, directory, document, argv_expected):
    """Test-only spawn target. The sole launcher emits a synthetic report."""
    if cut not in ('intent', 'report', 'advanced'):
        raise AssertionError('unknown fixture cut')

    def interrupted():
        pipe.send(cut)
        # The parent must kill the process. A clean wakeup must never make progress.
        pipe.recv()
        raise AssertionError('fixture child unexpectedly released')

    def launch(argv):
        if argv != argv_expected:
            raise AssertionError('unexpected synthetic launch command')
        if cut == 'intent':
            interrupted()
        with (directory / guard.REPORT).open('x', encoding='utf-8') as report:
            json.dump(document, report, allow_nan=False)
            report.flush()
            os.fsync(report.fileno())
        if cut == 'report':
            interrupted()
        return 0

    with pipe, patch.object(guard.backend, '__file__', str(source)), patch.object(
        subprocess, 'Popen', side_effect=AssertionError('real acceptance execution is disabled'),
    ):
        result = guard.guarded_suite(programs, reports, version=VERSION, directory=directory,
                                     launch=launch)
        if cut != 'advanced' or result != dict(state='advanced', suite='repair', rerun=[]):
            raise AssertionError('unexpected guarded result before interruption')
        interrupted()


class GuardedSuiteProcessTests(unittest.TestCase):
    write = fixture.NextSuiteTests.write
    expected_command = fixture.NextSuiteTests.expected_command

    def setUp(self):
        fixture.NextSuiteTests.setUp(self)
        self.reports['repair'].unlink()

    def test_cold_read_after_process_death_never_relaunches(self):
        ctx = multiprocessing.get_context('spawn')
        for cut, files in (
            ('intent', {guard.INTENT}),
            ('report', {guard.INTENT, guard.REPORT}),
            ('advanced', {guard.INTENT, guard.REPORT, guard.FINISHED}),
        ):
            with self.subTest(cut=cut):
                directory = self.outside / cut
                directory.mkdir()
                self.destination = directory / guard.REPORT
                source = self.checks / 's713_backend.py'
                parent, child = ctx.Pipe()
                process = ctx.Process(
                    target=guarded_child,
                    args=(child, cut, source, self.programs, self.reports, directory,
                          self.documents['repair'], self.expected_command('repair', 'previous_repair')),
                )
                with parent, child:
                    process.start()
                    child.close()
                    try:
                        self.assertTrue(parent.poll(60), f'child did not reach {cut}')
                        self.assertEqual(parent.recv(), cut)
                        self.assertTrue(process.is_alive())
                        saved = {path.name: path.read_bytes() for path in directory.iterdir()}
                        self.assertEqual(set(saved), files)
                        if guard.REPORT in saved:
                            self.assertEqual(json.loads(saved[guard.REPORT]), self.documents['repair'])
                    finally:
                        if process.is_alive():
                            process.kill()
                        process.join(10)
                        self.assertFalse(process.is_alive())
                        exit_code = process.exitcode
                        process.close()
                self.assertNotIn(exit_code, (None, 0))

                forbidden = Mock(side_effect=AssertionError('cold read must not relaunch'))
                expected = (dict(state='advanced', suite='repair', rerun=[]) if cut == 'advanced'
                            else dict(state='pending', suite='repair'))
                self.assertEqual(guard.guarded_suite(
                    self.programs, self.reports, version=VERSION, directory=directory, launch=forbidden,
                ), expected)
                forbidden.assert_not_called()
                self.assertEqual({path.name: path.read_bytes() for path in directory.iterdir()}, saved)
                self.assertFalse(self.reports['repair'].exists())


if __name__ == '__main__':
    unittest.main()
