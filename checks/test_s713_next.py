"""Offline next-suite tests. A callback records the command and supplies fake reports."""
from copy import deepcopy
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import s713_next as runner
import test_s713_set as fixture


class NextSuiteTests(unittest.TestCase):
    write = fixture.AcceptanceSetTests.write

    def setUp(self):
        fixture.AcceptanceSetTests.setUp(self)
        host = self.programs['host']
        for sidecar in ('batch', 'lab'):
            self.programs[sidecar] = self.programs[sidecar].rename(
                host.with_name(f'workflow-{sidecar}{host.suffix}'))
        self.outside = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.destination = self.outside / 'next.json'

    def next(self, *, launch=None, destination=None):
        return runner.next_suite(
            self.programs, self.reports, version=fixture.VERSION,
            destination=self.destination if destination is None else destination, launch=launch,
        )

    def files(self):
        return {group: path.read_bytes() for group, path in self.reports.items() if path.is_file()}

    def emit(self, group, *, mutate=None):
        def callback(argv):
            document = deepcopy(self.documents[group])
            if mutate is not None:
                mutate(document)
            self.destination.write_text(json.dumps(document), encoding='utf-8')
            return 0
        return Mock(side_effect=callback)

    def expected_command(self, group, *baselines):
        command = (
            sys.executable, '-I', '-B', '-X', 'utf8', str(self.checks / 's713_backend.py'),
            str(self.programs['host']), str(self.programs['fixture']),
            '--suite', group, '--report', str(self.destination),
        )
        return command + tuple(
            item for baseline in baselines
            for item in ('--' + baseline.replace('_', '-'), str(self.programs[baseline]))
        )

    def test_complete_set_does_not_invoke_callback(self):
        forbidden = Mock(side_effect=AssertionError('complete evidence must not start checks'))
        self.assertEqual(self.next(launch=forbidden), dict(state='complete', suite=None, rerun=[]))
        forbidden.assert_not_called()
        self.assertFalse(self.destination.exists())

    def test_ready_only_plans_first_missing_suite(self):
        self.reports['recovery'].unlink()
        self.reports['replay'].unlink()
        original_reports = self.reports.copy()
        originals = self.files()
        self.assertEqual(self.next(), dict(state='ready', suite='recovery', rerun=['recovery', 'replay']))
        self.assertEqual(self.files(), originals)
        self.assertEqual(self.reports, original_reports)
        self.assertFalse(self.destination.exists())

    def test_invocation_pins_arguments_and_advances_only_first_stale_group(self):
        stale = dict(self.documents['recovery'], version='5.51.2')
        self.write('recovery', stale)
        self.reports['replay'].unlink()
        originals = self.files()
        original_reports = self.reports.copy()
        original_programs = self.programs.copy()
        launch = self.emit('recovery')
        self.assertEqual(self.next(launch=launch), dict(state='advanced', suite='recovery', rerun=['replay']))
        launch.assert_called_once_with(self.expected_command('recovery', 'previous', 'previous_pr'))
        self.assertEqual(self.files(), originals)
        self.assertEqual(self.reports, original_reports)
        self.assertEqual(self.programs, original_programs)
        self.assertEqual(json.loads(self.destination.read_bytes()), self.documents['recovery'])

    def test_single_remaining_replay_uses_both_original_baselines(self):
        self.reports['replay'].unlink()
        launch = self.emit('replay')
        self.assertEqual(self.next(launch=launch), dict(state='advanced', suite='replay', rerun=[]))
        launch.assert_called_once_with(self.expected_command('replay', 'previous_replay', 'previous_report'))

    def test_callback_failure_or_missing_report_is_not_retried(self):
        self.reports['repair'].unlink()
        for status in (1, False, 0):
            with self.subTest(status=status):
                launch = Mock(return_value=status)
                with self.assertRaises(ValueError):
                    self.next(launch=launch)
                launch.assert_called_once_with(self.expected_command('repair', 'previous_repair'))
                self.assertFalse(self.destination.exists())

    def test_existing_report_read_failure_does_not_trigger_replay(self):
        original_read = runner.evidence._report
        failed_once = []

        def read(path):
            if Path(path) == self.reports['repair'] and not failed_once:
                failed_once.append(True)
                raise OSError('fixture read interrupted')
            return original_read(path)

        launch = self.emit('repair')
        with patch.object(runner.evidence, '_report', side_effect=read), self.assertRaises(ValueError):
            self.next(launch=launch)
        self.assertEqual(failed_once, [True])
        launch.assert_not_called()
        self.assertFalse(self.destination.exists())

        self.reports['repair'].unlink()
        self.assertEqual(self.next(launch=launch), dict(state='advanced', suite='repair', rerun=[]))
        launch.assert_called_once()

    def test_changed_evidence_does_not_trigger_replay(self):
        launch = self.emit('repair')
        for reason in ('report_changed', 'inputs_changed'):
            with self.subTest(reason=reason):
                result = dict(consistent=False, rerun=['repair'], reasons={'repair': [reason]})
                with patch.object(runner.evidence, 'evaluate', return_value=result), self.assertRaises(ValueError):
                    self.next(launch=launch)
        launch.assert_not_called()
        self.assertFalse(self.destination.exists())

    def test_callback_exception_does_not_skip_source_verification(self):
        self.reports['repair'].unlink()
        callback_fault = RuntimeError('fixture launcher fault')

        def fail(argv):
            self.write('replay', dict(self.documents['replay'], seconds=2))
            raise callback_fault

        launch = Mock(side_effect=fail)
        with self.assertRaises(ValueError) as error:
            self.next(launch=launch)
        self.assertIs(error.exception.__cause__, callback_fault)
        launch.assert_called_once()
        self.assertFalse(self.destination.exists())

    def test_existing_relative_and_conflicting_outputs_reject_before_launch(self):
        stale = dict(self.documents['recovery'], version='5.51.2')
        self.write('recovery', stale)
        self.destination.write_text(fixture.PRIVATE, encoding='ascii')
        launch = Mock()
        for path in (self.destination, self.reports['recovery'], self.programs['host'],
                     Path('relative.json'), self.checks / 'new.json'):
            with self.subTest(path=path.name), self.assertRaises(ValueError):
                self.next(launch=launch, destination=path)
        launch.assert_not_called()
        self.assertEqual(self.destination.read_text(encoding='ascii'), fixture.PRIVATE)

    def test_forged_replacement_does_not_advance(self):
        self.reports['repair'].unlink()
        launch = self.emit('repair', mutate=lambda report: report['phases'][0].update(evidence_ok=False))
        with self.assertRaises(ValueError):
            self.next(launch=launch)
        launch.assert_called_once()
        self.assertFalse(self.reports['repair'].exists())

    def test_callback_cannot_replace_another_group_or_pinned_program(self):
        self.reports['repair'].unlink()
        for change in ('report', 'program'):
            with self.subTest(change=change):
                def launch_once(argv):
                    self.destination.write_text(json.dumps(self.documents['repair']), encoding='utf-8')
                    if change == 'report':
                        report = dict(self.documents['replay'], seconds=2)
                        self.write('replay', report)
                    else:
                        program = self.programs['previous_pr']
                        program.write_bytes(program.read_bytes() + b'different')
                    return 0

                launch = Mock(side_effect=launch_once)
                with self.assertRaises(ValueError):
                    self.next(launch=launch)
                launch.assert_called_once()
                self.assertFalse(self.reports['repair'].exists())
                self.destination.unlink(missing_ok=True)


if __name__ == '__main__':
    unittest.main()
