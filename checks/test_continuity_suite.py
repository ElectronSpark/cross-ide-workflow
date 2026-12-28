"""Offline tests for the unified acceptance runner; no child process starts."""
from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import s713_backend as runner


LEGACY = ('s712-escalation', 'batch-resume-pilot', 'batch-resume-tests',
          'smoke', 'remote-events', 's5b')
CONTINUITY = LEGACY + ('s714-handoff', 's714-settle', 's715-roles', 's715-delegate',
                       's715-boundary', 's715-discover', 's77')
RECOVERY = CONTINUITY + ('s714-receipt-actions', 's715-scope', 's716-inbox',
                         'pr-receipt-tests', 'pr-process-tests', 's716-receipt')
MARKER = b'WORKFLOW_S7_SYNTHETIC_EXECUTOR_ONLY_V1'
PRIVATE = 'private-child-output-must-not-leak'
OLD_VERSION = '5.45.0'
OLD_PR_VERSION = '5.46.0'
NEW_VERSION = '5.46.2'


class ContinuitySuite(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix='unified-runner-unit-')
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.bin = self.root / 'private-bin'
        self.bin.mkdir()
        (self.bin / 'old').mkdir()
        (self.bin / 'old-pr').mkdir()
        self.checks = self.root / 'checkout' / 'checks'
        self.checks.mkdir(parents=True)
        ext = '.exe' if os.name == 'nt' else ''
        self.host = self.bin / ('workflow' + ext)
        self.fixture = self.bin / ('executor' + ext)
        self.previous = self.bin / 'old' / ('workflow' + ext)
        self.previous_pr = self.bin / 'old-pr' / ('workflow' + ext)
        self.signature = b'MZ\0\0' if ext else b'\x7fELF'
        for index, path in enumerate((self.host, self.fixture, self.previous, self.previous_pr,
                                     self.bin / ('workflow-batch' + ext),
                                     self.bin / ('workflow-lab' + ext))):
            tag = MARKER if path == self.fixture else b'ordinary'
            path.write_bytes(self.signature + bytes([index]) + tag)
        for script in runner.SCRIPTS:
            (self.checks / script).touch()
        self.commands = []
        self.versions = []
        self.mode = None
        self.alter = None
        self.current = None

    def produce(self, phase):
        if phase.unit_tests or phase.test_count:
            count = {'batch-resume-tests': 11, 'pr-receipt-tests': 9, 'pr-process-tests': 2}[phase.name]
            return ('', f'Ran {count} tests in 0.230s\nOK\n')
        rows = []
        if phase.name == 's714-settle':
            rows.append(dict(synthetic=True, job=1, run=17, attempt=1,
                             request='00000000-0000-4000-8000-000000000001',
                             result_sha256='c' * 64, settlement_head=20, final_head=30,
                             registration_head=10, process_interruptions=2, accepted=[1, 2],
                             successor_run=21, codex_calls=6, quota_used=6))
        elif phase.name == 's715-roles':
            rows.append(dict(synthetic=True, incident=1, reports=2, verified=1,
                             observer_revoked=True, jobs=0, channel_used=0, runs=0))
        elif phase.name == 's715-delegate':
            for scenario, jobs in (
                ('permissions', 0), ('withdrawals', 0), ('generations', 0),
                ('withdraw_with_job', 1), ('verify_with_job', 1),
            ):
                rows.append(dict(synthetic=True, scenario=scenario, jobs=jobs, channel_used=0, runs=0))
            if '--previous' in phase.command:
                rows.append(dict(synthetic=True, scenario='downgrade', previous=OLD_VERSION,
                                 jobs=0, channel_used=0, runs=0))
        elif phase.name == 's715-discover':
            rows.append(dict(synthetic=True, scenario='repair_assignment_discovery',
                             jobs=0, channel_used=0, runs=0))
            rows.append(dict(synthetic=True, scenario='repair_assignment_hidden_with_job',
                             jobs=1, channel_used=0, runs=0))
        elif phase.name == 's715-scope':
            rows.extend((
                dict(synthetic=True, scenario='health_affected_count', jobs=2, affected=1,
                     observer_read_only=True, channel_used=0, runs=0),
                dict(synthetic=True, scenario='parallel_repair_scope', jobs=0, withdrawn=1,
                     verified=2, channel_used=0, runs=0),
            ))
        markers = list(phase.markers)
        for row in rows:
            # Some markers are exact JSON lines; others have content-based validators.
            if not any(self.same_json(marker, row) for marker in markers):
                markers.append(json.dumps(row))
        prefixes = [prefix for prefix in phase.prefixes if not any(line.startswith(prefix) for line in markers)]
        return ('\n'.join((*markers, *prefixes)) + '\n', '')

    @staticmethod
    def same_json(line, row):
        if not line.startswith('{'):
            return False
        return json.loads(line) == row


    def cli(self, *options):
        stdout, stderr = io.StringIO(), io.StringIO()
        original_run_phase = runner.run_phase

        def mock_phase(phase, *args, **kwargs):
            self.current = phase
            self.commands.append(phase)
            try:
                return original_run_phase(phase, *args, **kwargs)
            finally:
                self.current = None

        def mock_launch(command, directory, env, timeout):
            if command[-1] == '--version':
                executable = Path(command[0])
                self.versions.append(executable)
                version = {self.previous: OLD_VERSION, self.previous_pr: OLD_PR_VERSION}.get(
                    executable, NEW_VERSION)
                if self.mode == 'wrong-previous-pr' and executable == self.previous_pr:
                    version = OLD_VERSION
                if self.mode == 'wrong-previous' and executable == self.previous:
                    version = '5.44.0'
                return 0, f'KMOrchestrator（KanaMemoryOrchestrator） {version}\n', PRIVATE
            self.assertIsNotNone(self.current)
            self.assertEqual(command, self.current.command)
            good_stdout, good_stderr = self.produce(self.current)
            if self.alter:
                good_stdout, good_stderr = self.alter(self.current, good_stdout, good_stderr)
            return 0, good_stdout + PRIVATE + '\n', good_stderr + PRIVATE + '\n'

        argv = [str(Path(runner.__file__)), str(self.host), str(self.fixture), *map(str, options)]
        with (
            patch.object(sys, 'argv', argv),
            patch.object(runner, 'checks_directory', return_value=self.checks),
            patch.object(runner.tempfile, 'gettempdir', return_value=str(self.root)),
            patch.object(runner, 'run_phase', side_effect=mock_phase),
            patch.object(runner, 'launch', side_effect=mock_launch),
            patch.object(subprocess, 'Popen', side_effect=AssertionError('unexpected child process')),
            redirect_stdout(stdout),
            redirect_stderr(stderr),
        ):
            try:
                result = runner.main()
            except SystemExit as exc:
                result = exc.code
        output, errors = stdout.getvalue(), stderr.getvalue()
        self.assertNotIn(PRIVATE, output + errors)
        self.assertNotIn(str(self.bin), output + errors)
        return result, output, errors

    def test_default_retains_only_original_six(self):
        result, output, errors = self.cli()
        self.assertEqual(result, 0)
        self.assertEqual(errors, '')
        self.assertEqual(tuple(phase.name for phase in self.commands), LEGACY)
        report = json.loads(output)
        self.assertEqual(report['version'], NEW_VERSION)
        self.assertTrue(report['passed'])
        self.assertEqual(len(report['phases']), 6)
        self.assertNotIn('previous', report['sha256'])

    def assert_progress(self, errors, *, failed=(), phases=CONTINUITY):
        lines = [line for line in errors.splitlines() if line.startswith('[')]
        self.assertEqual(len(lines), 2 * len(phases))
        for index, phase in enumerate(phases, 1):
            head = f'[{index}/{len(phases)}] {phase}'
            self.assertEqual(lines[2 * index - 2], head + ' started')
            outcome = 'failed' if phase in failed else 'passed'
            self.assertRegex(
                lines[2 * index - 1],
                rf'^\[{index}/{len(phases)}\] {phase} {outcome} in [0-9]+\.[0-9]{{3}}s$',
            )

    def test_continuity_with_no_previous_runs_thirteen_and_reports_skip(self):
        target = self.root / 'summary.json'
        result, output, errors = self.cli('--suite', 'continuity', '--report', target)
        self.assert_progress(errors)
        self.assertEqual(result, 0)
        self.assertEqual(tuple(phase.name for phase in self.commands), CONTINUITY)
        report = json.loads(output)
        self.assertEqual(json.loads(target.read_bytes()), report)
        self.assertEqual(report['cross_version'], 'skipped')
        self.assertTrue(report['passed'])
        s77 = self.commands[-1].command
        self.assertEqual(s77[s77.index('--expected-version') + 1], NEW_VERSION)

    def test_previous_is_probed_and_only_passed_to_cross_version_phases(self):
        result, output, _ = self.cli('--suite', 'continuity', '--previous', self.previous)
        self.assertEqual(result, 0)
        self.assertIn(self.previous, self.versions)
        previous_phases = {phase.name for phase in self.commands if '--previous' in phase.command}
        self.assertEqual(previous_phases, {'s714-handoff', 's715-delegate'})
        for phase in self.commands:
            if phase.name in previous_phases:
                self.assertIn(self.previous, map(Path, phase.command[phase.command.index('--previous') + 1:]))
                self.assertIn('previous', phase.inputs)
        report = json.loads(output)
        self.assertEqual(report['cross_version'], 'passed')
        self.assertEqual(report['sha256']['previous'], hashlib.sha256(self.previous.read_bytes()).hexdigest())

    def test_previous_outside_continuity_and_wrong_version_are_rejected(self):
        result, output, _ = self.cli('--previous', self.previous)
        self.assertNotEqual(result, 0)
        self.assertFalse(output or self.commands or self.versions)
        self.mode = 'wrong-previous'
        result, output, _ = self.cli('--suite', 'continuity', '--previous', self.previous)
        self.assertNotEqual(result, 0)
        self.assertIn(self.previous, self.versions)
        self.assertFalse(output or self.commands)

    def test_previous_path_must_be_absolute_and_digest_distinct(self):
        result, output, _ = self.cli('--suite', 'continuity', '--previous', 'old/workflow')
        self.assertNotEqual(result, 0)
        self.assertFalse(output or self.commands or self.versions)
        self.previous.write_bytes(self.host.read_bytes())
        result, output, _ = self.cli('--suite', 'continuity', '--previous', self.previous)
        self.assertNotEqual(result, 0)
        self.assertFalse(output or self.commands)

    def test_digest_marker_required_and_absent_from_host(self):
        self.fixture.write_bytes(self.signature + MARKER[:-1])
        result, output, _ = self.cli('--suite', 'continuity')
        self.assertNotEqual(result, 0)
        self.assertFalse(output or self.commands)
        self.fixture.write_bytes(self.signature + MARKER)
        self.host.write_bytes(self.signature + MARKER)
        result, output, _ = self.cli('--suite', 'continuity')
        self.assertNotEqual(result, 0)
        self.assertFalse(output or self.commands)

    def test_success_exit_does_not_substitute_for_exact_unique_evidence(self):
        def near_match(phase, stdout, stderr):
            return (stdout.replace('S7.14b 通过 ·', 'S7.14b 近似 ·'), stderr)

        self.alter = near_match
        result, output, errors = self.cli('--suite', 'continuity')
        self.assert_progress(errors, failed=('s714-handoff',))
        self.assertEqual(tuple(phase.name for phase in self.commands), CONTINUITY)
        self.assertEqual(result, 1)
        report = json.loads(output)
        failed = [row for row in report['phases'] if not row['passed']]
        self.assertEqual([row['phase'] for row in failed], ['s714-handoff'])
        self.assertTrue(failed[0]['exit_ok'])
        self.assertFalse(failed[0]['evidence_ok'])

    def test_discovery_requires_separate_empty_and_queued_evidence(self):
        def wrong_queue_count(phase, stdout, stderr):
            if phase.name == 's715-discover':
                stdout = stdout.replace('"jobs": 1', '"jobs": 0')
            return stdout, stderr

        self.alter = wrong_queue_count
        result, output, _ = self.cli('--suite', 'continuity')
        self.assertEqual(result, 1)
        rows = [row for row in json.loads(output)['phases'] if not row['passed']]
        self.assertEqual([row['phase'] for row in rows], ['s715-discover'])
        self.assertFalse(rows[0]['evidence_ok'])

    def test_invalid_structured_evidence_fails_even_when_subprocess_exits_zero(self):
        for original, changed in [
            ('"codex_calls": 6', '"codex_calls": 7'),
            ('"accepted": [1, 2]', '"accepted": [true, 2]'),
            ('"job": 1', '"job": 1, "job": 1'),
        ]:
            with self.subTest(replacement=changed):
                def corrupt(phase, stdout, stderr):
                    if phase.name == 's714-settle':
                        self.assertIn(original, stdout)
                        stdout = stdout.replace(original, changed)
                    return stdout, stderr

                self.alter = corrupt
                result, output, _ = self.cli('--suite', 'continuity')
                self.assertEqual(result, 1)
                rows = [row for row in json.loads(output)['phases'] if not row['passed']]
                self.assertEqual([row['phase'] for row in rows], ['s714-settle'])
                self.assertTrue(rows[0]['exit_ok'])
                self.assertFalse(rows[0]['evidence_ok'])

    def test_previous_changed_during_scenario_cannot_pass_across_versions(self):
        def change_previous(phase, stdout, stderr):
            if phase.name == 's714-handoff':
                self.previous.write_bytes(self.signature + b'replaced')
            return stdout, stderr

        self.alter = change_previous
        result, output, _ = self.cli('--suite', 'continuity', '--previous', self.previous)
        self.assertEqual(result, 1)
        report = json.loads(output)
        self.assertFalse(report['programs_unchanged'])
        self.assertEqual(report['cross_version'], 'failed')

    def test_missing_or_repeated_cross_version_evidence_fails_without_log_leak(self):
        prefix = 'S7.14b 跨版本通过 ·'
        for repeated in (False, True):
            with self.subTest(repeated=repeated):
                self.commands.clear()
                self.versions.clear()

                def corrupt(phase, stdout, stderr):
                    if phase.name == 's714-handoff':
                        lines = stdout.splitlines()
                        cross = [line for line in lines if line.startswith(prefix)]
                        self.assertEqual(len(cross), 1)
                        lines = [line for line in lines if not line.startswith(prefix)]
                        if repeated:
                            lines += cross * 2
                        stdout = '\n'.join(lines) + '\n'
                    return stdout, stderr

                self.alter = corrupt
                result, output, _ = self.cli('--suite', 'continuity', '--previous', self.previous)
                self.assertEqual(result, 1)
                report = json.loads(output)
                self.assertEqual(report['cross_version'], 'failed')
                failed = [row['phase'] for row in report['phases'] if not row['passed']]
                self.assertEqual(failed, ['s714-handoff'])

    def test_recovery_runs_nineteen_and_leaves_both_optional_comparisons_skipped(self):
        result, output, errors = self.cli('--suite', 'recovery')
        self.assertEqual(result, 0)
        self.assertEqual(tuple(phase.name for phase in self.commands), RECOVERY)
        self.assert_progress(errors, phases=RECOVERY)
        report = json.loads(output)
        self.assertEqual((report['suite'], report['cross_version'], report['pr_cross_version']),
                         ('recovery', 'skipped', 'skipped'))
        scope = next(phase for phase in self.commands if phase.name == 's715-scope')
        self.assertEqual(scope.command[-2:], ('--expected-version', NEW_VERSION))
        self.assertEqual(self.versions, [self.host])

    def test_recovery_pins_two_distinct_old_programs_and_passes_each_to_its_own_phases(self):
        result, output, _ = self.cli('--suite', 'recovery', '--previous', self.previous,
                                     '--previous-pr', self.previous_pr)
        self.assertEqual(result, 0)
        self.assertEqual(self.versions, [self.host, self.previous, self.previous_pr])
        recipients = {phase.name: phase.command[-1] for phase in self.commands
                      if '--previous' in phase.command}
        self.assertEqual(recipients, {'s714-handoff': self.previous, 's715-delegate': self.previous,
                                      's716-inbox': self.previous_pr})
        report = json.loads(output)
        self.assertEqual((report['cross_version'], report['pr_cross_version']), ('passed', 'passed'))
        self.assertEqual(report['sha256']['previous_pr'],
                         hashlib.sha256(self.previous_pr.read_bytes()).hexdigest())

    def test_previous_pr_rejects_wrong_suite_relative_path_alias_and_wrong_version(self):
        for args in [
            ('--suite', 'continuity', '--previous-pr', self.previous_pr),
            ('--suite', 'recovery', '--previous-pr', 'relative/old'),
            ('--suite', 'recovery', '--previous-pr', self.host),
            ('--suite', 'recovery', '--previous', self.previous, '--previous-pr', self.previous),
        ]:
            with self.subTest(args=args):
                result, output, _ = self.cli(*args)
                self.assertEqual(result, 2)
                self.assertFalse(output or self.commands or self.versions)
        self.mode = 'wrong-previous-pr'
        result, output, _ = self.cli('--suite', 'recovery', '--previous-pr', self.previous_pr)
        self.assertEqual(result, 2)
        self.assertFalse(output or self.commands)
        self.assertIn(self.previous_pr, self.versions)

    def test_recovery_distinguishes_split_rejection_and_requires_all_evidence(self):
        def invalid_evidence(phase, stdout, stderr):
            replacements = {
                's714-receipt-actions': ('rejection and absent receipt only', 'durable successful receipt'),
                'pr-process-tests': ('Ran 2 tests', 'Ran 1 test'),
                's716-inbox': ('S7.16a 跨版本通过 ·', 'S7.16a 缺跨版本 ·'),
            }
            if phase.name in replacements:
                source, target = replacements[phase.name]
                stdout, stderr = stdout.replace(source, target), stderr.replace(source, target)
            return stdout, stderr

        self.alter = invalid_evidence
        result, output, errors = self.cli('--suite', 'recovery', '--previous-pr', self.previous_pr)
        self.assertEqual(result, 1)
        self.assertEqual(tuple(phase.name for phase in self.commands), RECOVERY)
        report = json.loads(output)
        self.assertEqual((report['cross_version'], report['pr_cross_version']), ('skipped', 'failed'))
        failed = [row['phase'] for row in report['phases'] if not row['passed']]
        self.assertEqual(failed, ['s714-receipt-actions', 's716-inbox', 'pr-process-tests'])
        self.assert_progress(errors, failed=failed, phases=RECOVERY)

    def test_recovery_rejects_an_additional_contradictory_action_result(self):
        def append_result(phase, stdout, stderr):
            if phase.name == 's714-receipt-actions':
                stdout += 'PASS split: durable successful receipt\n'
            return stdout, stderr

        self.alter = append_result
        result, output, _ = self.cli('--suite', 'recovery')
        self.assertEqual(result, 1)
        failed = [row for row in json.loads(output)['phases'] if not row['passed']]
        self.assertEqual([row['phase'] for row in failed], ['s714-receipt-actions'])
        self.assertTrue(failed[0]['exit_ok'])
        self.assertFalse(failed[0]['evidence_ok'])

    def test_recovery_rejects_additional_unittest_summary_or_ending(self):
        for contradicts in ('Ran 1 test in 0.001s', 'OK (skipped=1)', 'FAILED (failures=1)'):
            with self.subTest(line=contradicts):
                def append_unittest_result(phase, stdout, stderr):
                    if phase.name == 'pr-process-tests':
                        stderr += contradicts + '\n'
                    return stdout, stderr

                self.alter = append_unittest_result
                result, output, _ = self.cli('--suite', 'recovery')
                self.assertEqual(result, 1)
                failed = [row for row in json.loads(output)['phases'] if not row['passed']]
                self.assertEqual([row['phase'] for row in failed], ['pr-process-tests'])
                self.assertTrue(failed[0]['exit_ok'])
                self.assertFalse(failed[0]['evidence_ok'])

    def test_recovery_requires_the_additional_sweep_evidence(self):
        marker = 'S7.16d 通过 · 批量查效冷重开保留终态，不新增投递'
        for change in ('omit', 'repeat'):
            with self.subTest(change=change):
                def corrupt_sweep(phase, stdout, stderr):
                    if phase.name == 's716-receipt':
                        self.assertEqual(stdout.splitlines().count(marker), 1)
                        replacement = '' if change == 'omit' else marker + '\n' + marker + '\n'
                        stdout = stdout.replace(marker + '\n', replacement)
                    return stdout, stderr

                self.alter = corrupt_sweep
                result, output, _ = self.cli('--suite', 'recovery')
                self.assertEqual(result, 1)
                report = json.loads(output)
                self.assertEqual(len(report['phases']), 19)
                failed = [row for row in report['phases'] if not row['passed']]
                self.assertEqual([row['phase'] for row in failed], ['s716-receipt'])
                self.assertTrue(failed[0]['exit_ok'])
                self.assertFalse(failed[0]['evidence_ok'])

    def test_previous_pr_binary_drift_invalidates_only_its_comparison(self):
        def change_previous_pr(phase, stdout, stderr):
            if phase.name == 's716-inbox':
                self.previous_pr.write_bytes(self.signature + b'replaced')
            return stdout, stderr

        self.alter = change_previous_pr
        result, output, _ = self.cli('--suite', 'recovery', '--previous', self.previous,
                                     '--previous-pr', self.previous_pr)
        self.assertEqual(result, 1)
        report = json.loads(output)
        self.assertEqual((report['cross_version'], report['pr_cross_version']), ('passed', 'failed'))
        self.assertFalse(report['programs_unchanged'])



if __name__ == '__main__':
    unittest.main()
