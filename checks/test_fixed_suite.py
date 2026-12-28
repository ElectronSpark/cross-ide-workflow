"""Exercise the fixed suite routing without running Cargo, browsers or Pilot processes."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agent_host_sessions
import agent_sessions
import fixed_suite as suite
import s79_browser
from s713_backend import InvalidInput, MARKER


class FixedSuiteTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(redirect_stdout(StringIO()))
        self.enterContext(redirect_stderr(StringIO()))
        self.enterContext(patch.dict(os.environ, WORKFLOW_UI_SHOTS='unused', CARGO_TARGET_DIR='stale'))
        self.enterContext(patch.object(suite.shutil, 'which', return_value='test-tool'))
        self.process = self.enterContext(patch.object(suite.subprocess, 'run'))
        self.process.return_value.returncode = 0
        self.process.return_value.stdout = 'rustc version\nhost: test-native\n'

    def test_cargo_preflight_failures_are_environment_blocks(self):
        for command in ('-vV', 'fmt', 'clippy', 'metadata'):
            for status in (1, 101):
                def probe(args, **kwargs):
                    return subprocess.CompletedProcess(args, status if args[1] == command else 0,
                                                       stdout='host: test-native')

                self.process.reset_mock()
                self.process.side_effect = probe
                with self.subTest(command=command, status=status), self.assertRaises(SystemExit) as error:
                    suite.main([])
                self.assertEqual(error.exception.code, 2)
                self.assertEqual(self.process.call_args.args[0][1], command)
                self.assertFalse(any('--check' in call.args[0] for call in self.process.call_args_list))

    def test_cargo_metadata_requires_native_target_and_suppresses_json(self):
        suite.check_cargo()
        calls = self.process.call_args_list
        self.assertEqual([tuple(call.args[0]) for call in calls], [
            ('rustc', '-vV'), ('cargo', 'fmt', '--version'), ('cargo', 'clippy', '--version'),
            ('cargo', 'metadata', '--locked', '--offline', '--format-version', '1',
             '--filter-platform', 'test-native'),
        ])
        self.assertEqual(calls[-1].kwargs['stdout'], subprocess.DEVNULL)
        self.assertNotIn('stderr', calls[-1].kwargs)
        self.process.return_value.stdout = 'unknown host'
        with self.assertRaises(SystemExit) as error:
            suite.check_cargo()
        self.assertEqual(error.exception.code, 2)

    def assert_pilot_status(self, action, expected):
        with patch.object(runpy, 'run_path', side_effect=action), patch.object(sys, 'argv', ['-c', 'pilot']):
            try:
                exec(suite.PILOT, {})
            except SystemExit as error:
                self.process.return_value.returncode = error.code
            except Exception:
                self.process.return_value.returncode = 1
            else:
                self.fail('failed Pilot was swallowed')
            with self.assertRaises(SystemExit) as result:
                suite.run(*suite.PYTHON, 'pilot')
            self.assertEqual(result.exception.code, expected)

    def test_pilot_failures_require_an_explicit_assertion(self):
        for failure, expected in ((OSError(), 2), (subprocess.TimeoutExpired('child', 1), 2),
                                  (InvalidInput(), 2), (ImportError(), 2), (RuntimeError(), 2),
                                  (SystemExit(1), 2), (SystemExit(10), 2), (AssertionError(), 10)):
            with self.subTest(failure=failure):
                self.assert_pilot_status(failure, expected)

    def test_browser_handshake_and_exit_block_but_postcheck_regresses(self):
        pilot = Mock(port=50001, path=Path('workflow-s4-test/pilot'))
        before = dict(mode='pilot', busy=False, revision=5)
        child = self.enterContext(patch.object(subprocess, 'Popen')).return_value.__enter__.return_value
        pair = 'a' * 20 + '\n'
        for handshake, status, expected in (('', 0, 2), (pair, 1, 2), (pair, 0, 10)):
            with self.subTest(handshake=bool(handshake), status=status):
                pilot.status.side_effect = [before, dict(before, revision=6)]
                child.stdout, child.returncode = StringIO(handshake), status
                child.communicate.return_value = ('PASS', None)
                self.assert_pilot_status(lambda *a, **kw: agent_host_sessions.audit_browser(pilot, 1), expected)
        pilot.status.side_effect = None
        pilot.status.return_value = before
        for signal, expected in (('INVALID', 2), ('HOLD', 10)):
            child.stdout = StringIO(pair + signal + '\n')
            child.communicate.return_value = ('{"passed":"wrong-scenario"}', None)
            self.assert_pilot_status(lambda *a, **kw: s79_browser.browser(pilot, 'race'), expected)
        with patch.object(agent_sessions, 'baseline', return_value=1), \
                patch.object(agent_sessions, 'rows', return_value=({'id': 'A1'}, {'id': 'A2'})), \
                patch.object(agent_sessions, 'mutate'), patch.object(agent_sessions, 'business_state') as state:
            for signal, expected in (('INVALID', 2), ('READY', 10)):
                state.side_effect = ['before', 'changed']
                child.stdout = StringIO(pair + signal + '\n')
                child.communicate.return_value = ('PASS', None)
                self.assert_pilot_status(lambda *a, **kw: agent_sessions.browser_trial(pilot), expected)

    def test_direct_api_and_tool_failures(self):
        for error, expected in ((AssertionError(), 10), (InvalidInput(), 2), (FileNotFoundError(), 2)):
            with patch.object(suite, 'run_pilots', side_effect=error), self.assertRaises(SystemExit) as result:
                suite.main([])
            self.assertEqual(result.exception.code, expected)
        self.process.return_value.returncode = 1
        with self.assertRaises(SystemExit) as result:
            suite.run('node', 'checks/desktop_nav_ui.cjs')
        self.assertEqual(result.exception.code, 2)

    def test_old_host_script_cannot_silently_skip_charges(self):
        for name in ('pending_charge', 'same_case'):
            with patch.object(agent_host_sessions, name, None), self.assertRaises(SystemExit) as error:
                suite.run_pilots(Path('host.exe'), Path('fixture.exe'))
            self.assertEqual(error.exception.code, 2)
        self.process.assert_not_called()

    def test_baseline_without_close_race_is_blocked(self):
        with patch.object(Path, 'is_file', autospec=True, return_value=False) as exists, \
                self.assertRaises(SystemExit) as error:
            suite.run_pilots(Path('host.exe'), Path('fixture.exe'))
        exists.assert_called_once_with(Path('checks/coord_close_race.py'))
        self.assertEqual(error.exception.code, 2)
        self.process.assert_not_called()

    def test_gui_requires_node_and_working_browser_before_build(self):
        for node in (False, True):
            with self.subTest(node=node), patch.object(
                    suite.shutil, 'which', side_effect=lambda name: name != 'node' or node):
                self.process.return_value.returncode = 1
                with self.assertRaises(SystemExit) as error:
                    suite.main(['--gui'])
                self.assertEqual(error.exception.code, 2)
                self.assertEqual(self.process.call_count, int(node))

    def test_unsafe_temp_rejected_before_build(self):
        for path in (Path.cwd(), Path(tempfile.gettempdir()) / 'Workflow35/live/test'):
            with patch.object(suite.tempfile, 'gettempdir', return_value=str(path)):
                with self.assertRaises(SystemExit) as error:
                    suite.main([])
                self.assertEqual(error.exception.code, 2)
        self.process.assert_not_called()

    def test_one_offline_build_and_one_fixture_per_fresh_target(self):
        with patch.object(suite, 'run_pilots') as pilots:
            suite.main([])
            suite.main(['--gui'])
        (host, fixture, plain), (second, _, gui) = [call.args for call in pilots.call_args_list]
        self.assertFalse(plain)
        self.assertTrue(gui)
        self.assertEqual(host.parent.parent, fixture.parent)
        self.assertNotEqual(host.parent.parent, second.parent.parent)
        self.assertNotIn('WORKFLOW_UI_SHOTS', os.environ)
        commands = [call.args[0] for call in self.process.call_args_list]
        builds = [cmd for cmd in commands if cmd[:2] == ('cargo', 'build')]
        self.assertEqual(len(builds), 2)
        for command in builds:
            self.assertTrue({'--locked', '--offline', 'workflow', 'workflow-batch',
                             'workflow-coordinate'} <= set(command))
        self.assertEqual(sum(cmd[0] == 'rustc' and 'checks/s7_fixture.rs' in cmd for cmd in commands), 2)

    def test_default_and_gui_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            host = root / 'workflow.exe'
            fixture = root / 'fixture.exe'
            coordinator = root / 'workflow-coordinate.exe'
            for path in (host, coordinator, root / 'workflow-batch.exe'):
                path.write_bytes(b'MZ00' + path.name.encode())
            fixture.write_bytes(b'MZ00' + MARKER)
            for gui in (False, True):
                with self.subTest(gui=gui), patch.object(suite, 'run') as run, \
                        patch.object(agent_sessions, 'trial') as trial, \
                        patch.object(agent_sessions, 'api_trial') as api:
                    suite.run_pilots(host, fixture, gui)
                    commands = [call.args for call in run.call_args_list]
                    scripts = [cmd[len(suite.PYTHON):] if cmd[0] == sys.executable else cmd[1:] for cmd in commands]
                    self.assertIn(('checks/s4_web.py', host), scripts)
                    self.assertIn(('checks/smoke.py', host, fixture, *(['--gui'] if gui else [])), scripts)
                    self.assertEqual(scripts[2:5], [
                        (f'checks/{name}.py', host, fixture, coordinator)
                        for name in ('coord_pilot', 'resident_pilot', 'coord_close_race')
                    ])
                    self.assertEqual(sum(cmd[0] == 'checks/coord_close_race.py' for cmd in scripts), 1)
                    self.assertIn(('checks/agent_host_sessions.py', host, fixture,
                                   *(['--browser'] if gui else [])), scripts)
                    self.assertEqual(sum(cmd[0] == 'checks/agent_host_sessions.py' for cmd in scripts), 1)
                    self.assertFalse(any(cmd[0] == 'checks/cost_pending.py' for cmd in scripts))
                    if gui:
                        api.assert_not_called()
                        for name in ('agent_sessions.py', 'overview_pilot.py', 'desktop_nav_ui.cjs',
                                     'desktop_parallel.py'):
                            self.assertIn(('checks/' + name, host), scripts)
                    else:
                        api.assert_called_once_with(trial.return_value.__enter__.return_value)
                        self.assertEqual(len(scripts), 6)
            with self.assertRaises(InvalidInput):
                suite.run_pilots(host, host)
            self.process.assert_not_called()


if __name__ == '__main__':
    unittest.main()
