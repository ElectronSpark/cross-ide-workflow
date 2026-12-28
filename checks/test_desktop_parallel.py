"""Offline tests for desktop regression selection and independent workers."""
from collections import Counter
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import os
from pathlib import Path
import sys
from threading import Barrier, Lock
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import desktop_parallel as desktop


class DesktopParallelTests(unittest.TestCase):
    def test_default_concurrency_tracks_capacity_and_task_count(self):
        for cores, tasks, expected in ((None, 5, 1), (2, 5, 1), (4, 5, 2), (32, 5, 3), (32, 1, 1)):
            with self.subTest(cores=cores, tasks=tasks):
                with patch.object(desktop.os, 'cpu_count', return_value=cores):
                    self.assertEqual(desktop.worker_count(desktop.SCENARIOS[:tasks], None), expected)
        self.assertEqual(desktop.worker_count(desktop.SCENARIOS, 2), 2)

    def test_two_workers_overlap_and_failed_scene_is_never_relaunched(self):
        scenes = desktop.SCENARIOS
        pair = Barrier(2)
        lock = Lock()
        calls = Counter()
        active = peak = 0

        def launch(executable, scenario, width):
            nonlocal active, peak
            self.assertEqual((executable, width), (Path('test.exe'), 1280))
            with lock:
                calls[scenario] += 1
                active += 1
                peak = max(active, peak)
            try:
                if scenario in scenes[:2]:
                    pair.wait(10)
                if scenario == 'editor':
                    raise RuntimeError('private fixture detail')
                return desktop.Outcome(scenario != 'trees', 'browser', 'AssertionError' if scenario == 'trees' else '')
            finally:
                with lock:
                    active -= 1

        result, reported_peak = desktop.run_selected(Path('test.exe'), scenes, 1280, 2, launch)
        self.assertEqual(peak, 2)
        self.assertEqual(reported_peak, peak)
        self.assertEqual(active, 0)
        self.assertEqual(calls, Counter(scenes))
        self.assertEqual(list(result), list(scenes))
        self.assertEqual({scene: value.passed for scene, value in result.items()},
                         dict(editor=False, race=True, trees=False, topology=True, resource_need=True))
        self.assertEqual(result['editor'].error, 'RuntimeError')
        self.assertEqual(result['trees'].phase, 'browser')
        self.assertTrue(all(value.seconds >= 0 for value in result.values()))

    def test_worker_surfaces_only_typed_stage_marker(self):
        process = Mock(returncode=4)
        process.communicate.return_value = ('\nprivate output\nDESKTOP_WORKER browser AssertionError\n', None)
        with patch.object(desktop.subprocess, 'Popen') as run:
            run.return_value.__enter__.return_value = process
            result = desktop.launch_worker(Path('test.exe'), 'editor', 1024)
        self.assertEqual(result, desktop.Outcome(False, 'browser', 'AssertionError'))
        args, kwargs = run.call_args
        self.assertIn('-I', args[0])
        self.assertIn('-B', args[0])
        self.assertEqual(args[0][-3:], ['test.exe', 'editor', '1024'])
        self.assertEqual(kwargs['stderr'], desktop.subprocess.DEVNULL)
        self.assertEqual(kwargs['stdout'], desktop.subprocess.PIPE)
        process.communicate.assert_called_once_with(timeout=desktop.WORKER_LIMIT)

    def test_worker_timeout_stops_isolated_process_without_retry(self):
        process = Mock()
        process.communicate.side_effect = desktop.subprocess.TimeoutExpired(
            'synthetic', 1, output=b'DESKTOP_WORKER setup\nprivate output\n',
        )
        with (patch.object(desktop.subprocess, 'Popen') as run,
              patch.object(desktop, 'stop_worker') as stop):
            run.return_value.__enter__.return_value = process
            result = desktop.launch_worker(Path('test.exe'), 'editor', 1024)
        self.assertEqual(result, desktop.Outcome(False, 'setup', 'TimeoutExpired'))
        run.assert_called_once()
        stop.assert_called_once_with(process)

    def test_success_requires_completed_postcheck_and_successful_process_exit(self):
        stages = '\n'.join(f'DESKTOP_WORKER {phase}' for phase in desktop.PHASES)
        complete = stages + '\nDESKTOP_WORKER postcheck complete\n'
        self.assertTrue(desktop.worker_outcome(0, complete).passed)
        self.assertFalse(desktop.worker_outcome(0, stages).passed)
        self.assertFalse(desktop.worker_outcome(0, 'DESKTOP_WORKER postcheck complete').passed)
        self.assertFalse(desktop.worker_outcome(1, complete).passed)

    def test_cli_runs_only_selected_and_reports_failed_batch(self):
        binary = Path.cwd() / ('workflow.exe' if os.name == 'nt' else 'workflow')
        out, err = StringIO(), StringIO()
        outcomes = dict(editor=desktop.Outcome(False, 'setup', 'ValueError', 1.25),
                        race=desktop.Outcome(True, seconds=2))
        with (patch.object(desktop, 'isolated', return_value=binary),
              patch.object(desktop, 'binary', return_value='pinned'),
              patch.object(desktop, 'run_selected', return_value=(outcomes, 2)) as run,
              redirect_stdout(out), redirect_stderr(err)):
            result = desktop.main([str(binary), '--scenario', 'editor', '--scenario', 'race',
                                   '--jobs', '2', '--width', '1024'])
        self.assertEqual(result, 1)
        run.assert_called_once_with(binary, ['editor', 'race'], 1024, 2)
        self.assertEqual(out.getvalue().splitlines(), [
            'FAIL editor 1.25s setup ValueError', 'PASS race 2.00s', 'Peak workers 2',
        ])
        self.assertFalse(err.getvalue())

    def test_invalid_inputs_never_launch(self):
        with patch.object(desktop, 'run_selected') as run, redirect_stderr(StringIO()):
            absolute = str(Path.cwd() / ('workflow.exe' if os.name == 'nt' else 'workflow'))
            for argv in (
                ['relative.exe'], [str(Path.cwd() / 'wrong.exe')],
                [absolute, '--jobs', '4'], [absolute, '--width', '1023'],
                [absolute, '--scenario', 'editor', '--scenario', 'editor'],
            ):
                with self.subTest(argv=argv), self.assertRaises(SystemExit):
                    desktop.main(argv)
        run.assert_not_called()

    def test_default_launcher_can_be_mocked(self):
        with patch.object(desktop, 'launch_worker', return_value=desktop.Outcome(True)) as launch:
            outcomes, peak = desktop.run_selected(Path('test.exe'), ['editor'], 1280, 1)
        self.assertTrue(outcomes['editor'].passed)
        self.assertEqual(peak, 1)
        launch.assert_called_once_with(Path('test.exe'), 'editor', 1280)


if __name__ == '__main__':
    unittest.main()
