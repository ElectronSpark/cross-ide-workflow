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
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import s713_backend as runner


def lab_output(width):
    moved, left, first, tree, merged, reverse, later = (digit * width for digit in 'abcdef1')
    return (
        f'H3 blocked base/goal/branch drift and stale CAS, rebuilt from {moved}\n'
        f'H4 rejected 12/10 ({left} + {first}), rechecked 10/10 tree {tree}\n'
        f'H5 observed merge #5 {merged}, revert #8 {reverse}, preserved {later}, simulated publish/rollback 1/1\n'
        'H6 blocked duplicate claim and external edits, preserved both worktrees\n'
    )


LEGACY = ('s712-escalation', 'batch-resume-pilot', 'batch-resume-tests',
          'smoke', 'remote-events', 's5b')
CONTINUITY = LEGACY + ('s714-handoff', 's714-settle', 's715-roles', 's715-delegate',
                       's715-boundary', 's715-discover', 's77')
RECOVERY = CONTINUITY + ('s714-receipt-actions', 's715-scope', 's716-inbox',
                         'pr-receipt-tests', 'pr-process-tests', 's716-receipt',
                         'pr-audit-tests', 's716-audit', 'pr-sweep-tests',
                         'pr-pages-tests', 's716-pages')
REPAIR = ('batch-resume-pilot', 'batch-resume-tests', 'repair-receipt-tests',
          's718-receipt', 's718-parallel', 's719-plan', 'repair-binding',
          'revision-inspection', 'repair-handoff-tests', 's719-handoff')
REPLAY = ('s720-packet', 's720-replay', 's720-resume')
REPORT = ('s722-replay', 's722-dispute', 'replay-relay-tests', 'replay-reserved-tests',
          'replay-start-tests', 's722-relay')
MARKER = b'WORKFLOW_S7_SYNTHETIC_EXECUTOR_ONLY_V1'
PRIVATE = 'private-child-output-must-not-leak'
OLD_VERSION = '5.45.0'
OLD_PR_VERSION = '5.46.0'
OLD_REPAIR_VERSION = '5.47.0'
NEW_VERSION = '5.49.0'


class ContinuitySuite(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix='unified-runner-unit-')
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.bin = self.root / 'private-bin'
        self.bin.mkdir()
        (self.bin / 'old').mkdir()
        (self.bin / 'old-pr').mkdir()
        (self.bin / 'old-repair').mkdir()
        (self.bin / 'old-replay').mkdir()
        (self.bin / 'old-report').mkdir()
        self.checks = self.root / 'checkout' / 'checks'
        self.checks.mkdir(parents=True)
        ext = '.exe' if os.name == 'nt' else ''
        self.host = self.bin / ('workflow' + ext)
        self.fixture = self.bin / ('executor' + ext)
        self.previous = self.bin / 'old' / ('workflow' + ext)
        self.previous_pr = self.bin / 'old-pr' / ('workflow' + ext)
        self.previous_repair = self.bin / 'old-repair' / ('workflow' + ext)
        self.previous_replay = self.bin / 'old-replay' / ('workflow' + ext)
        self.previous_report = self.bin / 'old-report' / ('workflow' + ext)
        self.report_version = '5.50.0'
        self.signature = b'MZ\0\0' if ext else b'\x7fELF'
        for index, path in enumerate((self.host, self.fixture, self.previous, self.previous_pr, self.previous_repair,
                                     self.previous_replay, self.previous_report,
                                     self.bin / ('workflow-batch' + ext),
                                     self.bin / ('workflow-lab' + ext))):
            tag = MARKER if path == self.fixture else b'ordinary'
            path.write_bytes(self.signature + bytes([index]) + tag)
        for script in (
            *runner.selected_scripts(continuity=True, recovery=True),
            *runner.selected_scripts(repair=True),
            *runner.selected_scripts(replay=True, replay_reports=True),
        ):
            (self.checks / script).touch()
        self.commands = []
        self.versions = []
        self.mode = None
        self.alter = None
        self.current = None
        self.replay_version = '5.50.0'
        self.exit_fail = None

    def produce(self, phase):
        if phase.name == 's720-packet':
            lines = [
                'S7.20a pilot 通过 · 独立 Pilot/自托管边界，无派发',
                'S7.20a selfhost 通过 · 独立 Pilot/自托管边界，无派发',
            ]
            if '--baseline' in phase.command:
                lines.append('S7.20a baseline 通过 · 独立 Pilot/自托管边界，无派发')
            return '\r\n'.join(lines) + '\r\n', ''
        if phase.name == 's718-receipt':
            lines = [
                'S7.18a 处置岗通过 · 断线原号查效，同号分岗隔离，退回后接续',
                'S7.18a 复验岗通过 · 断线原号查效，冷重开及换证隔离',
            ]
            if '--baseline' in phase.command:
                lines.extend([
                    'S7.18a 旧版对照通过 · 5.47.0 本岗只支持按号查回执',
                    'S7.18a 跨版只读通过 · 5.47.0 回读已停机的 5.49.0 账本，原件与水位不变',
                ])
            else:
                lines.append('S7.18a 旧版对照跳过 · 未提供受信 5.47.0 宿主')
            return '\n'.join(lines) + '\n', ''
        results = {
            's720-replay': ['PASS Pilot replay: isolated revision, divergence, restart and no dispatch'],
            's722-replay': [
                'PASS Pilot replay report: unresolved, matched, divergent, restart and no dispatch',
                'PASS replay report boundaries: selfhost refusal and 5.50.0 offline reader rejection',
            ],
            's722-dispute': [
                f'PASS S7.22b {self.replay_version}: unresolved and different block acceptance, '
                'matched permits explicit acceptance',
                *([f'PASS S7.22o {self.replay_version}: disputed in-flight work receipt preserved '
                   'without another claim'] if tuple(map(int, self.replay_version.split('.'))) >= (5, 51, 3) else []),
            ],
            's722-relay': [
                'PASS S7.22d replay relay: different confirmed, matched pending, restart without resend',
                'PASS S7.22i guarded replay: unresolved required, version drift retains reservation without worker',
                'PASS S7.22j replay start: original receipt confirmed after restart, unsent request remains pending',
                'PASS S7.22k replay follow: original receipt gates one worker and one result send, cold lookup only',
                'PASS S7.22m replay result ready: cold history permits one deferred send, restart without rerun or resend',
            ],
            's720-resume': [
                'PASS Pilot replay receipt: lost final read, cold history and no rerun',
                'PASS S7.20f replay intent: replaced and sibling directories cannot rerun',
            ],
            's718-parallel': [
                'S7.18b 通过 · 同岗双故障分别查效，原查无未重发，两池分步恢复，无派发',
                'S7.18b 双票通过 · 原票独立，新版本逐案复验与批量查效，无派发',
            ],
            's719-plan': [
                'S7.19a pilot 通过 · 修订计划只读验证，无派发',
                'S7.19a selfhost 通过 · 修订计划只读验证，无派发',
            ],
            'repair-binding': [
                'PASS exact diagnosed report proof, same-tip variants, malformed and missing proof refusal',
            ],
        }
        results.update({
            'revision-inspection': [
                'PASS revision inspection: baseline, staged, conflict and preservation without writes',
            ],
            's719-handoff': [
                'PASS Pilot repair handoff: exact report, dependency wait, link race and restart without dispatch',
                'PASS Pilot repair handoff: missing revision preserves only its PR without writes',
            ],
        })
        if phase.name == 's716-receipt':
            return ('初始化完成 pilot · http://127.0.0.1:55716\n'
                    'S7.16b 通过 · 单次发送、断线后原回执查效与冷重开，无派发\n'
                    'S7.16d 通过 · 批量查效冷重开保留终态，不新增投递\n'
                    'S7.16e 通过 · 首次原信封复核拒绝串回的 200 和 409，无重发\n'
                    'S7.16l 通过 · 查效期间检查点漂移拒写，保留原件并停止查效，无重发\n'
                    'S7.16n 通过 · 收件目录换位拒绝重发，原址恢复只查原件\n', '')
        if phase.name == 's716-audit':
            return ('初始化完成 pilot · http://127.0.0.1:55716\n'
                    'S7.16f 通过 · 历史回执逐条只读核对，无重发\n', '')
        if phase.name == 's716-pages':
            return ('初始化完成 pilot · http://127.0.0.1:55716\n'
                    'S7.16q 通过 · 未决窗口落盘后中断，冷启只确认末条，下一轮从头查，无重发\n', '')
        if phase.name == 's5b':
            return lab_output(40), ''
        test_counts = {'batch-resume-tests': 11, 'pr-receipt-tests': 20, 'pr-process-tests': 2,
                       'repair-receipt-tests': 6, 'repair-handoff-tests': 9, 'pr-audit-tests': 5,
                       'pr-sweep-tests': 19, 'pr-pages-tests': 14, 'replay-relay-tests': 11,
                       'replay-reserved-tests': 11, 'replay-start-tests': 6}
        if phase.name in test_counts:
            count = test_counts[phase.name]
            return '', f"{'.' * count}\n{'-' * 70}\nRan {count} tests in 0.230s\n\nOK\n"
        if phase.name in results:
            return '\n'.join(results[phase.name]) + '\n', ''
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


    def cli(self, *options, legacy_args=None):
        stdout, stderr = io.StringIO(), io.StringIO()
        original_run_phase = runner.run_phase
        replay = 'replay' in options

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
                version = {self.previous: OLD_VERSION, self.previous_pr: OLD_PR_VERSION,
                           self.previous_repair: OLD_REPAIR_VERSION, self.previous_replay: NEW_VERSION,
                           self.previous_report: self.report_version}.get(
                    executable, self.replay_version if replay else NEW_VERSION)
                if self.mode == 'wrong-previous-replay' and executable == self.previous_replay:
                    version = OLD_REPAIR_VERSION
                if self.mode == 'wrong-previous-repair' and executable == self.previous_repair:
                    version = OLD_PR_VERSION
                if self.mode == 'wrong-previous-pr' and executable == self.previous_pr:
                    version = OLD_VERSION
                if self.mode == 'wrong-previous' and executable == self.previous:
                    version = '5.44.0'
                noisy = not replay or self.mode == 'noisy-previous-replay' and executable == self.previous_replay
                return 0, f'KMOrchestrator（KanaMemoryOrchestrator） {version}\n', PRIVATE if noisy else ''
            self.assertIsNotNone(self.current)
            self.assertEqual(command, self.current.command)
            good_stdout, good_stderr = self.produce(self.current)
            if self.alter:
                good_stdout, good_stderr = self.alter(self.current, good_stdout, good_stderr)
            if self.current.name in (*REPLAY, *REPORT):
                return int(self.current.name == self.exit_fail), good_stdout, good_stderr
            if self.current.test_count or self.current.name in ('s5b', *REPAIR[-3:], *RECOVERY[-6:]):
                return 0, good_stdout, good_stderr
            return 0, good_stdout + PRIVATE + '\n', good_stderr + PRIVATE + '\n'

        argv = [str(Path(runner.__file__)), str(self.host), str(self.fixture), *map(str, options)]
        with (
            patch.object(sys, 'argv', argv),
            patch.object(runner, '__file__', str(self.checks / 's713_backend.py')),
            patch.object(runner.tempfile, 'gettempdir', return_value=str(self.root)),
            patch.object(runner, 'run_phase', side_effect=mock_phase),
            patch.object(runner, 'launch', side_effect=mock_launch),
            patch.object(subprocess, 'Popen', side_effect=AssertionError('unexpected child process')),
            redirect_stdout(stdout),
            redirect_stderr(stderr),
        ):
            try:
                result = runner.main() if legacy_args is None else runner.run(legacy_args)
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

    def test_script_replacement_stops_remaining_phases(self):
        target = self.checks / runner.SCRIPTS[3]

        def replace_script(phase, stdout, stderr):
            if phase.name == 's712-escalation':
                replacement = target.with_suffix('.new')
                replacement.write_text(PRIVATE, encoding='utf-8')
                replacement.replace(target)
            return stdout, stderr

        self.alter = replace_script
        result, output, errors = self.cli('--suite', 'continuity', '--previous', self.previous)
        self.assertEqual(result, 1)
        report = json.loads(output)
        self.assertEqual([phase.name for phase in self.commands], ['s712-escalation'])
        self.assertFalse(report['passed'])
        self.assertFalse(report['scripts_unchanged'])
        self.assertTrue(report['programs_unchanged'])
        self.assertRegex(report['scripts_sha256'], r'^[a-f0-9]{64}$')
        self.assertFalse(report['phases'][0]['passed'])
        self.assertFalse(report['phases'][0]['scripts_unchanged'])
        self.assertEqual(report['cross_version'], 'failed')
        self.assertNotIn(str(target), output + errors)

    def test_no_report_replay_ignores_unselected_report_script(self):
        target = self.checks / runner.REPORT_SCRIPTS[-1]

        def replace_script(phase, stdout, stderr):
            if phase.name == REPLAY[0]:
                target.write_text(PRIVATE, encoding='utf-8')
            return stdout, stderr

        self.alter = replace_script
        result, output, _ = self.cli('--suite', 'replay', '--previous-replay', self.previous_replay)
        self.assertEqual(result, 0)
        report = json.loads(output)
        self.assertTrue(report['scripts_unchanged'])
        self.assertTrue(all(phase['scripts_unchanged'] for phase in report['phases']))
        self.assertEqual(report['replay_cross_version'], 'passed')
        self.assertEqual(report['report_cross_version'], 'skipped')
        self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY)

    def test_report_dependency_removal_invalidates_cross_version_evidence(self):
        self.replay_version = '5.51.0'
        target = self.checks / 'repair_replay_follow.py'

        def remove_dependency(phase, stdout, stderr):
            if phase.name == 'replay-start-tests':
                target.unlink()
            return stdout, stderr

        self.alter = remove_dependency
        result, output, errors = self.cli(
            '--suite', 'replay', '--previous-replay', self.previous_replay,
            '--previous-report', self.previous_report)
        self.assertEqual(result, 1)
        report = json.loads(output)
        self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY + REPORT[:-1])
        self.assertEqual(report['replay_cross_version'], 'failed')
        self.assertEqual(report['report_cross_version'], 'failed')
        self.assertFalse(report['phases'][-1]['scripts_unchanged'])
        self.assertNotIn(str(target), errors)

    def test_missing_selected_script_prevents_launch(self):
        cases = (
            ('s713', runner.SCRIPTS[3], ()),
            ('s713', 's76.py', ()),
            ('continuity', runner.CONTINUITY_SCRIPTS[0], ()),
            ('recovery', runner.RECOVERY_SCRIPTS[0], ()),
            ('repair', runner.REPAIR_SCRIPTS[0], ()),
            ('replay', runner.REPLAY_SCRIPTS[0], ()),
            ('replay', 's719_plan.py', ()),
            ('replay', runner.REPORT_SCRIPTS[-1], ('--previous-report', self.previous_report)),
            ('s713', 's713_backend.py', ()),
        )
        for suite, name, extra in cases:
            with self.subTest(suite=suite, missing=name):
                target = self.checks / name
                target.unlink()
                try:
                    result, output, errors = self.cli('--suite', suite, *extra)
                    self.assertEqual(result, 2)
                    self.assertFalse(output or self.commands or self.versions)
                    self.assertNotIn(str(target), errors)
                finally:
                    target.touch()

    def test_lab_requires_complete_ordered_git_evidence(self):
        phase = runner.Phase('s5b', (), ())
        valid = lab_output(40)
        for width in (40, 64):
            for newline in ('\n', '\r\n'):
                with self.subTest(width=width, newline=newline):
                    self.assertTrue(phase.verified(lab_output(width).replace('\n', newline), ''))
        reversed_lines = ''.join(reversed(valid.splitlines(keepends=True)))
        invalid = {
            'only-prefixes': ('H3 \nH4 \nH5 \nH6 \n', ''),
            'out-of-order-failures': ('H5 FAIL\nH3 FAIL\nH6 FAIL\nH4 FAIL\n', ''),
            'out-of-order-valid-lines': (reversed_lines, ''),
            'extra-error': (valid, 'error\n'),
            'simulated-rollback-failed': (valid.replace('rollback 1/1', 'rollback 0/1'), ''),
            'extra-line': (valid + 'extra evidence\n', ''),
            'missing-final-newline': (valid.rstrip('\n'), ''),
            'mixed-digest-widths': (valid.replace('a' * 40, 'a' * 64), ''),
            'zero-digest': (valid.replace('b' * 40, '0' * 40), ''),
            'uppercase-digest': (valid.replace('c' * 40, 'C' * 40), ''),
            'empty': ('', ''),
        }
        for name, (stdout, stderr) in invalid.items():
            with self.subTest(name=name):
                self.assertFalse(phase.verified(stdout, stderr))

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

    def test_recovery_runs_twenty_four_and_leaves_both_optional_comparisons_skipped(self):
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

    def test_recovery_preflight_requires_audit_script_and_transitive_dependency(self):
        entry = self.checks / 's713_backend.py'
        entry.touch()
        files = (*runner.CONTINUITY_SCRIPTS, *runner.CONTINUITY_DEPENDENCIES,
                 *runner.RECOVERY_SCRIPTS, *runner.RECOVERY_DEPENDENCIES)
        for name in files:
            (self.checks / name).touch()
        for name, suite in (
            ('s716_audit.py', 'recovery'), ('s79_trust.py', 'recovery'),
            ('s4b_web.py', 'backend'), ('s714_snapshot.py', 'continuity'),
            ('verify_snapshot.py', 'continuity'),
        ):
            with self.subTest(missing=name), patch.object(runner, '__file__', str(entry)):
                path = self.checks / name
                self.assertEqual(runner.checks_directory(continuity=True, recovery=True), self.checks)
                path.unlink()
                try:
                    pattern = f'Required sibling {suite} check scripts'
                    with self.assertRaisesRegex(ValueError, pattern):
                        runner.checks_directory(continuity=True, recovery=True)
                    if suite != 'recovery':
                        with self.assertRaisesRegex(ValueError, pattern):
                            runner.checks_directory(continuity=True)
                    else:
                        self.assertEqual(runner.checks_directory(continuity=True), self.checks)
                    if suite == 'backend':
                        with self.assertRaisesRegex(ValueError, pattern):
                            runner.checks_directory()
                    else:
                        self.assertEqual(runner.checks_directory(), self.checks)
                finally:
                    path.touch()

    def test_portable_preflight_excludes_unexecuted_optional_imports(self):
        entry = self.checks / 's713_backend.py'
        entry.touch()
        files = (*runner.CONTINUITY_SCRIPTS, *runner.CONTINUITY_DEPENDENCIES,
                 *runner.RECOVERY_SCRIPTS, *runner.RECOVERY_DEPENDENCIES,
                 *runner.REPAIR_SCRIPTS, *runner.REPAIR_DEPENDENCIES,
                 *runner.REPAIR_SUITE_DEPENDENCIES, *runner.REPLAY_SCRIPTS,
                 *runner.REPLAY_DEPENDENCIES)
        omitted = {'s4_mcp.py', 'batch_revision_scan.py'}
        for name in omitted:
            (self.checks / name).unlink(missing_ok=True)
        for name in set(files) - omitted:
            (self.checks / name).touch()
        with patch.object(runner, '__file__', str(entry)):
            self.assertEqual(runner.checks_directory(continuity=True), self.checks)
            self.assertEqual(runner.checks_directory(continuity=True, recovery=True), self.checks)
            for suite in ('repair', 'replay'):
                with self.subTest(suite=suite):
                    with self.assertRaisesRegex(ValueError, 'Required sibling backend check scripts'):
                        runner.checks_directory(**{suite: True})
            (self.checks / 'batch_revision_scan.py').touch()
            self.assertEqual(runner.checks_directory(repair=True), self.checks)
            self.assertEqual(runner.checks_directory(replay=True), self.checks)

    def test_recovery_requires_audit_marker_and_exact_unit_counts(self):
        def corrupt(phase, stdout, stderr):
            if phase.name == 's716-audit':
                return stdout + stdout, stderr
            if phase.name == 'pr-audit-tests':
                return stdout, stderr.replace('.....', '...').replace('Ran 5 tests', 'Ran 3 tests')
            if phase.name == 'pr-sweep-tests':
                return stdout, stderr.replace(' tests in ', ' tests skipped in ')
            return stdout, stderr

        self.alter = corrupt
        result, output, errors = self.cli('--suite', 'recovery')
        self.assertEqual(result, 1)
        failed = [row['phase'] for row in json.loads(output)['phases'] if not row['passed']]
        self.assertEqual(failed, list(RECOVERY[-5:-2]))
        self.assert_progress(errors, failed=RECOVERY[-5:-2], phases=RECOVERY)
        audit = next(phase for phase in self.commands if phase.name == 's716-audit')
        self.assertEqual(audit.command[-3:], (self.host, '--expected-version', NEW_VERSION))
        self.assertEqual(audit.inputs, ('host', 'batch'))

    def test_audit_requires_exact_pilot_startup_and_terminal_output(self):
        result, _, _ = self.cli('--suite', 'recovery')
        self.assertEqual(result, 0)
        audit = next(phase for phase in self.commands if phase.name == 's716-audit')
        stdout, stderr = self.produce(audit)
        self.assertTrue(audit.verified(stdout.replace('55716', '65535'), stderr))
        self.assertTrue(audit.verified(stdout.replace('55716', '1'), stderr))
        for altered, errors in (
            (stdout.replace('55716', '65536'), ''),
            (stdout.replace('55716', '0'), ''),
            (stdout.replace('127.0.0.1', 'localhost'), ''),
            (stdout.split('\n', 1)[1], ''),
            ('extra\n' + stdout, ''),
            (stdout + 'extra\n', ''),
            (stdout, '\n'),
        ):
            with self.subTest(altered=altered, errors=errors):
                self.assertFalse(audit.verified(altered, errors))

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

    def test_legacy_unittest_groups_require_complete_clean_output(self):
        groups = {
            'batch-resume-tests': 11, 'pr-receipt-tests': 20,
            'pr-process-tests': 2, 'repair-receipt-tests': 6,
        }
        for suite in ('recovery', 'repair'):
            result, _, _ = self.cli('--suite', suite)
            self.assertEqual(result, 0)
        stages = {phase.name: phase for phase in self.commands if phase.name in groups}
        self.assertEqual(stages.keys(), groups.keys())
        for name, count in groups.items():
            phase = stages[name]
            self.assertEqual(phase.test_count, count)
            stdout, stderr = self.produce(phase)
            with self.subTest(phase=name):
                self.assertTrue(phase.verified(stdout, stderr.replace('\n', '\r\n')))
                summary_only = f'Ran {count} tests in 0.230s\nOK\n'
                for output, verdict in [
                    ('FAIL\n', summary_only),
                    (stdout, summary_only),
                    ('FAIL\n', stderr),
                    (stdout, stderr.replace('.' * count, '.' * (count - 1), 1)),
                    (stdout, stderr.replace('OK', 'OK (skipped=1)')),
                    (stdout, stderr.rstrip()),
                ]:
                    self.assertFalse(phase.verified(output, verdict))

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

    def test_recovery_requires_sweep_exact_receipt_and_checkpoint_drift_evidence(self):
        markers = ('S7.16d 通过 · 批量查效冷重开保留终态，不新增投递',
                   'S7.16e 通过 · 首次原信封复核拒绝串回的 200 和 409，无重发',
                   'S7.16l 通过 · 查效期间检查点漂移拒写，保留原件并停止查效，无重发',
                   'S7.16n 通过 · 收件目录换位拒绝重发，原址恢复只查原件')
        for change in ('omit', 'repeat', 'reorder'):
            for marker in markers:
                def corrupt_sweep(phase, stdout, stderr):
                    if phase.name == 's716-receipt':
                        self.assertEqual(stdout.splitlines().count(marker), 1)
                        if change == 'reorder':
                            startup, first, *later = stdout.splitlines(keepends=True)
                            marked = marker + '\n'
                            later.remove(marked)
                            stdout = startup + marked + first + ''.join(later)
                        else:
                            replacement = '' if change == 'omit' else marker + '\n' + marker + '\n'
                            stdout = stdout.replace(marker + '\n', replacement)
                    return stdout, stderr

                with self.subTest(change=change, marker=marker):
                    self.alter = corrupt_sweep
                    result, output, _ = self.cli('--suite', 'recovery')
                    self.assertEqual(result, 1)
                    report = json.loads(output)
                    self.assertEqual(len(report['phases']), len(RECOVERY))
                    failed = [row for row in report['phases'] if not row['passed']]
                    self.assertEqual([row['phase'] for row in failed], ['s716-receipt'])
                    self.assertTrue(failed[0]['exit_ok'])
                    self.assertFalse(failed[0]['evidence_ok'])

    def test_recovery_rejects_receipt_and_sweep_counts_from_before_the_drift_fix(self):
        def stale_count(phase, stdout, stderr):
            if phase.name == 'pr-receipt-tests':
                stderr = stderr.replace('.' * 20, '.' * 17).replace('Ran 20 tests', 'Ran 17 tests')
            if phase.name == 'pr-sweep-tests':
                stderr = f".......\n{'-' * 70}\nRan 7 tests in 0.230s\n\nOK\n"
            return stdout, stderr

        self.alter = stale_count
        result, output, _ = self.cli('--suite', 'recovery')
        self.assertEqual(result, 1)
        report = json.loads(output)
        self.assertEqual(len(report['phases']), len(RECOVERY))
        failed = [row for row in report['phases'] if not row['passed']]
        self.assertEqual([row['phase'] for row in failed], ['pr-receipt-tests', 'pr-sweep-tests'])
        self.assertTrue(all(row['exit_ok'] and not row['evidence_ok'] for row in failed))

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


    def test_repair_runs_only_ten_and_accepts_old_argument_namespace(self):
        legacy_args = SimpleNamespace(host=self.host, fixture=self.fixture, report=None)
        result, output, stderr = self.cli(legacy_args=legacy_args)
        self.assertEqual(result, 0)
        self.assertEqual(tuple(phase.name for phase in self.commands), LEGACY)
        self.assertEqual(stderr, '')
        self.assertNotIn('suite', json.loads(output))
        self.commands.clear()
        self.versions.clear()
        self.host.with_name('workflow-lab' + self.host.suffix).unlink()
        result, output, stderr = self.cli('--suite', 'repair')
        self.assertEqual(result, 0)
        report = json.loads(output)
        self.assertEqual(tuple(phase.name for phase in self.commands), REPAIR)
        self.assert_progress(stderr, phases=REPAIR)
        self.assertEqual((report['suite'], report['repair_cross_version']), ('repair', 'skipped'))
        self.assertNotIn('cross_version', report)
        self.assertNotIn('pr_cross_version', report)
        for phase in self.commands[3:6]:
            self.assertEqual(phase.command[-2:], ('--expected-version', NEW_VERSION))
        batch = self.host.with_name('workflow-batch' + self.host.suffix)
        self.assertEqual(self.commands[6].command[-1], batch)
        self.assertEqual(self.commands[7].command[-1], batch)
        self.assertEqual(self.commands[8].command[-7:],
                         ('-m', 'unittest', 'discover', '-s', self.checks, '-p', 'test_repair_handoff.py'))
        self.assertEqual(self.commands[9].command[-4:],
                         (self.host, self.fixture, '--expected-version', NEW_VERSION))

    def test_new_repair_groups_require_clean_terminal_evidence_and_unchanged_inputs(self):
        def corrupt(phase, stdout, stderr):
            if phase.name == 'revision-inspection':
                return stdout + PRIVATE + '\n', stderr
            if phase.name == 'repair-handoff-tests':
                return stdout, stderr.replace('Ran 9 tests', 'Ran 8 tests')
            if phase.name == 's719-handoff':
                self.fixture.write_bytes(self.signature + b'changed')
                return stdout, PRIVATE
            return stdout, stderr

        self.alter = corrupt
        result, output, errors = self.cli('--suite', 'repair')
        self.assertEqual(result, 1)
        failed = [row for row in json.loads(output)['phases'] if not row['passed']]
        self.assertEqual([row['phase'] for row in failed], list(REPAIR[-3:]))
        self.assertTrue(all(not row['evidence_ok'] for row in failed))
        self.assertFalse(failed[-1]['programs_unchanged'])
        self.assert_progress(errors, failed=REPAIR[-3:], phases=REPAIR)

    def test_repair_rejects_previous_handoff_count_and_single_success_line(self):
        def previous(phase, stdout, stderr):
            if phase.name == 'repair-handoff-tests':
                return '', f".......\n{'-' * 70}\nRan 7 tests in 0.230s\n\nOK\n"
            if phase.name == 's719-handoff':
                return stdout.splitlines(keepends=True)[0], stderr
            return stdout, stderr

        self.alter = previous
        result, output, errors = self.cli('--suite', 'repair')
        self.assertEqual(result, 1)
        rows = json.loads(output)['phases']
        self.assertEqual(tuple(row['phase'] for row in rows), REPAIR)
        failed = [row for row in rows if not row['passed']]
        self.assertEqual(tuple(row['phase'] for row in failed), REPAIR[-2:])
        self.assertTrue(all(row['exit_ok'] and not row['evidence_ok'] for row in failed))
        self.assert_progress(errors, failed=REPAIR[-2:], phases=REPAIR)

    def test_repair_preflight_requires_indirect_handoff_dependencies(self):
        entry = self.checks / 's713_backend.py'
        entry.touch()
        for name in (*runner.REPAIR_SCRIPTS, *runner.REPAIR_DEPENDENCIES, *runner.REPAIR_SUITE_DEPENDENCIES):
            (self.checks / name).touch()
        with patch.object(runner, '__file__', str(entry)):
            self.assertEqual(runner.checks_directory(repair=True), self.checks)
            for name in ('s719_handoff.py', 's715_boundary.py', 'test_repair_binding.py', 'verify_snapshot.py'):
                with self.subTest(name=name):
                    missing = self.checks / name
                    missing.unlink()
                    try:
                        with self.assertRaisesRegex(ValueError, 'Required sibling backend check scripts'):
                            runner.checks_directory(repair=True)
                        self.assertEqual(runner.checks_directory(), self.checks)
                    finally:
                        missing.touch()

    def test_new_real_repair_groups_reject_extra_output_around_exact_marker(self):
        for name in ('revision-inspection', 's719-handoff'):
            for prefix, suffix, stderr in [
                ('FAILED before marker\n', '', ''),
                ('unrelated line\n', '', ''),
                ('', 'unrelated line\n', ''),
                ('', '', '\n'),
            ]:
                with self.subTest(phase=name, prefix=prefix, suffix=suffix, stderr=stderr):
                    self.commands.clear()

                    def corrupt(phase, stdout, original_stderr):
                        if phase.name == name:
                            return prefix + stdout + suffix, stderr
                        return stdout, original_stderr

                    self.alter = corrupt
                    result, output, errors = self.cli('--suite', 'repair')
                    self.assertEqual(result, 1)
                    failed = [row for row in json.loads(output)['phases'] if not row['passed']]
                    self.assertEqual([row['phase'] for row in failed], [name])
                    self.assertTrue(failed[0]['exit_ok'])
                    self.assertFalse(failed[0]['evidence_ok'])
                    self.assert_progress(errors, failed=(name,), phases=REPAIR)

    def test_repair_baseline_only_reaches_receipt_and_requires_both_markers(self):
        args = ('--suite', 'repair', '--previous-repair', self.previous_repair)
        result, output, _ = self.cli(*args)
        self.assertEqual(result, 0)
        self.assertEqual(self.versions, [self.host, self.previous_repair])
        receipt, = [phase for phase in self.commands if '--baseline' in phase.command]
        self.assertEqual(receipt.name, 's718-receipt')
        self.assertEqual(receipt.command[-2:], ('--baseline', self.previous_repair))
        self.assertEqual(json.loads(output)['repair_cross_version'], 'passed')
        self.commands.clear()

        def missing_cross(phase, stdout, stderr):
            return stdout.replace('S7.18a 跨版只读通过 ·', 'S7.18a 跨版材料丢失 ·'), stderr

        self.alter = missing_cross
        result, output, errors = self.cli(*args)
        self.assertEqual(result, 1)
        self.assertEqual(tuple(phase.name for phase in self.commands), REPAIR)
        self.assertEqual(json.loads(output)['repair_cross_version'], 'failed')
        self.assert_progress(errors, failed=('s718-receipt',), phases=REPAIR)

    def test_repair_rejects_wrong_suite_path_digest_and_version(self):
        for args in [
            ('--suite', 'recovery', '--previous-repair', self.previous_repair),
            ('--suite', 'repair', '--previous-pr', self.previous_pr),
            ('--suite', 'repair', '--previous-repair', 'relative/old'),
            ('--suite', 'repair', '--previous-repair', self.host),
        ]:
            with self.subTest(args=args):
                result, output, _ = self.cli(*args)
                self.assertEqual(result, 2)
                self.assertFalse(output or self.commands or self.versions)
        original = self.previous_repair.read_bytes()
        self.previous_repair.write_bytes(self.host.read_bytes())
        result, output, _ = self.cli('--suite', 'repair', '--previous-repair', self.previous_repair)
        self.assertEqual(result, 2)
        self.assertFalse(output or self.commands or self.versions)
        self.previous_repair.write_bytes(original)
        self.mode = 'wrong-previous-repair'
        result, output, _ = self.cli('--suite', 'repair', '--previous-repair', self.previous_repair)
        self.assertEqual(result, 2)
        self.assertFalse(output or self.commands)
        self.assertIn(self.previous_repair, self.versions)

    def test_repair_rejects_contradictory_or_unexpected_cross_version_evidence(self):
        skipped = 'S7.18a 旧版对照跳过 · 未提供受信 5.47.0 宿主'
        cross_ok = 'S7.18a 跨版只读通过 · 5.47.0 回读已停机的 5.49.0 账本，原件与水位不变'
        cross_failed = 'S7.18a 跨版只读失败 · 不兼容'
        old_ok = 'S7.18a 旧版对照通过 · 5.47.0 本岗只支持按号查回执'
        for baseline, change in [
            (False, 'skip with cross success'), (False, 'skip with cross failure'),
            (True, 'success with skip'), (True, 'success with failure'),
            (True, 'missing old comparison only'), (True, 'wrong candidate version'),
        ]:
            with self.subTest(change=change):
                def corrupt(phase, stdout, stderr):
                    if phase.name != 's718-receipt':
                        return stdout, stderr
                    if change == 'skip with cross success':
                        return stdout + cross_ok + '\n', stderr
                    if change in ('skip with cross failure', 'success with failure'):
                        return stdout, stderr + cross_failed + '\n'
                    if change == 'success with skip':
                        return stdout + skipped + '\n', stderr
                    if change == 'missing old comparison only':
                        return stdout.replace(old_ok + '\n', ''), stderr
                    return stdout.replace('已停机的 5.49.0', '已停机的 5.49.1'), stderr

                self.commands.clear()
                self.alter = corrupt
                args = ('--previous-repair', self.previous_repair) if baseline else ()
                result, output, _ = self.cli('--suite', 'repair', *args)
                self.assertEqual(result, 1)
                report = json.loads(output)
                self.assertEqual(report['repair_cross_version'], 'failed' if baseline else 'skipped')
                self.assertEqual([row['phase'] for row in report['phases'] if not row['passed']],
                                 ['s718-receipt'])

    def test_repair_cross_version_pass_does_not_hide_another_group_failure(self):
        def missing_binding(phase, stdout, stderr):
            return ('', stderr) if phase.name == 'repair-binding' else (stdout, stderr)

        self.alter = missing_binding
        result, output, _ = self.cli('--suite', 'repair', '--previous-repair', self.previous_repair)
        self.assertEqual(result, 1)
        report = json.loads(output)
        self.assertFalse(report['passed'])
        self.assertEqual(report['repair_cross_version'], 'passed')
        self.assertEqual([row['phase'] for row in report['phases'] if not row['passed']],
                         ['repair-binding'])

    def test_repair_rejects_duplicate_evidence_bad_counts_and_digest_drift(self):
        def drift(phase, stdout, stderr):
            if phase.name == 'repair-receipt-tests':
                stderr += 'Ran 1 test in 0.001s\n'
            if phase.name == 's718-parallel':
                stdout += phase.markers[0] + '\n'
            if phase.name == 's718-receipt':
                self.previous_repair.write_bytes(self.signature + b'changed')
            return stdout, stderr

        self.alter = drift
        result, output, errors = self.cli('--suite', 'repair', '--previous-repair', self.previous_repair)
        self.assertEqual(result, 1)
        report = json.loads(output)
        self.assertFalse(report['programs_unchanged'])
        self.assertEqual(report['repair_cross_version'], 'failed')
        failed = [row['phase'] for row in report['phases'] if not row['passed']]
        self.assertEqual(failed, ['repair-receipt-tests', 's718-receipt', 's718-parallel'])
        self.assert_progress(errors, failed=failed, phases=REPAIR)

    def test_replay_runs_only_three_without_lab_and_skips_baseline(self):
        self.host.with_name('workflow-lab' + self.host.suffix).unlink()
        self.replay_version = '5.51.0'
        target = self.root / 'replay.json'
        result, output, errors = self.cli('--suite', 'replay', '--report', target)
        self.assertEqual(result, 0)
        self.assert_progress(errors, phases=REPLAY)
        self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY)
        self.assertEqual(self.versions, [self.host])
        summary = json.loads(output)
        self.assertEqual(json.loads(target.read_bytes()), summary)
        self.assertEqual((summary['suite'], summary['version'], summary['replay_cross_version']),
                         ('replay', '5.51.0', 'skipped'))
        self.assertEqual(set(summary['sha256']), {'host', 'batch', 'fixture'})
        for phase in self.commands:
            self.assertEqual(phase.command[-4:], (self.host, self.fixture, '--expected-version', '5.51.0'))
            self.assertEqual(phase.inputs, ('host', 'batch', 'fixture'))

    def test_replay_baseline_is_pinned_and_used_only_by_packet(self):
        result, output, _ = self.cli('--suite', 'replay', '--previous-replay', self.previous_replay)
        self.assertEqual(result, 0)
        self.assertEqual(self.versions, [self.host, self.previous_replay])
        packet, = [phase for phase in self.commands if '--baseline' in phase.command]
        self.assertEqual((packet.name, packet.command[-2:], packet.inputs[-1]),
                         ('s720-packet', ('--baseline', self.previous_replay), 'previous_replay'))
        summary = json.loads(output)
        self.assertEqual((summary['replay_cross_version'], summary['previous_replay_version']), ('passed', '5.49.0'))
        self.assertEqual(summary['sha256']['previous_replay'], hashlib.sha256(self.previous_replay.read_bytes()).hexdigest())

    def test_replay_rejects_unsupported_or_reused_binaries_before_scenarios(self):
        for args in (
            ('--suite', 'repair', '--previous-replay', self.previous_replay),
            ('--suite', 'replay', '--previous-replay', 'relative/old'),
            ('--suite', 'replay', '--previous-replay', self.host),
            ('--suite', 'replay', '--previous-repair', self.previous_repair),
        ):
            with self.subTest(args=args):
                result, output, _ = self.cli(*args)
                self.assertEqual(result, 2)
                self.assertFalse(output or self.commands or self.versions)
        for mode, version in (('wrong-previous-replay', '5.50.0'), ('noisy-previous-replay', '5.50.0'),
                              (None, '5.49.0')):
            with self.subTest(mode=mode, version=version):
                self.mode, self.replay_version = mode, version
                result, output, _ = self.cli('--suite', 'replay', '--previous-replay', self.previous_replay)
                self.assertEqual(result, 2)
                self.assertFalse(output or self.commands)
        self.replay_version = '5.50.0'
        self.versions.clear()
        self.previous_replay.write_bytes(self.host.read_bytes())
        result, output, _ = self.cli('--suite', 'replay', '--previous-replay', self.previous_replay)
        self.assertEqual(result, 2)
        self.assertFalse(output or self.commands or self.versions)

    def test_replay_version_segments_reject_overflow_and_leading_zeroes(self):
        for version in ('1234567890.50.0', '5.' + '1' * 5000 + '.0', '5.50.0000000000',
                        '05.50.0', '5.050.0', '5.50.00'):
            with self.subTest(version=version[:24]):
                self.replay_version = version
                result, output, _ = self.cli('--suite', 'replay')
                self.assertEqual(result, 2)
                self.assertFalse(output or self.commands)
        self.replay_version = '5.50.123456789'
        result, output, _ = self.cli('--suite', 'replay')
        self.assertEqual(result, 0)
        self.assertEqual(json.loads(output)['version'], self.replay_version)

    def test_replay_packet_requires_all_ordered_lines_and_empty_stderr(self):
        for baseline, mutation in (
            (False, 'extra-baseline'), (True, 'missing-baseline'), (True, 'wrong-order'),
            (True, 'duplicate'), (True, 'stderr'), (True, 'blank-line'),
        ):
            with self.subTest(baseline=baseline, mutation=mutation):
                def corrupt(phase, stdout, stderr):
                    if mutation == 'extra-baseline':
                        stdout += 'S7.20a baseline 通过 · 独立 Pilot/自托管边界，无派发\r\n'
                    elif mutation == 'missing-baseline':
                        stdout = '\r\n'.join(stdout.split('\r\n')[:2]) + '\r\n'
                    elif mutation == 'wrong-order':
                        pilot, selfhost, tail = stdout.split('\r\n', 2)
                        stdout = '\r\n'.join((selfhost, pilot, tail))
                    elif mutation == 'duplicate':
                        stdout += stdout.split('\r\n', 1)[0] + '\r\n'
                    elif mutation == 'stderr':
                        stderr = '\n'
                    else:
                        stdout += '\n'
                    return stdout, stderr

                self.commands.clear()
                self.alter = corrupt
                flags = ('--previous-replay', self.previous_replay) if baseline else ()
                result, output, _ = self.cli('--suite', 'replay', *flags)
                self.assertEqual(result, 1)
                summary = json.loads(output)
                self.assertEqual(summary['replay_cross_version'], 'failed' if baseline else 'skipped')
                self.assertEqual([phase.name for phase in self.commands], ['s720-packet'])
                self.assertTrue(summary['phases'][0]['exit_ok'])
                self.assertFalse(summary['phases'][0]['evidence_ok'])

    def test_replay_stops_on_failed_run_and_preserves_independent_cross_result(self):
        self.exit_fail = 's720-replay'
        result, output, _ = self.cli('--suite', 'replay', '--previous-replay', self.previous_replay)
        self.assertEqual(result, 1)
        summary = json.loads(output)
        self.assertEqual(summary['replay_cross_version'], 'passed')
        self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY[:2])
        self.assertTrue(summary['phases'][-1]['evidence_ok'])
        self.assertFalse(summary['phases'][-1]['exit_ok'])

    def test_replay_resume_requires_both_success_lines_in_order(self):
        for defect in ('missing-intent', 'reversed', 'repeated-intent'):
            with self.subTest(defect=defect):
                self.commands.clear()

                def alter(phase, stdout, stderr):
                    if phase.name != 's720-resume':
                        return stdout, stderr
                    first, second = stdout.splitlines(keepends=True)
                    if defect == 'missing-intent':
                        return first, stderr
                    if defect == 'reversed':
                        return second + first, stderr
                    return stdout + second, stderr

                self.alter = alter
                result, output, _ = self.cli('--suite', 'replay')
                self.assertEqual(result, 1)
                phases = json.loads(output)['phases']
                self.assertEqual([item['phase'] for item in phases], list(REPLAY))
                self.assertEqual([item['phase'] for item in phases if not item['passed']], ['s720-resume'])
                self.assertFalse(phases[-1]['evidence_ok'])

    def test_replay_rejects_candidate_drift_even_with_valid_packet_evidence(self):
        def drift(phase, stdout, stderr):
            self.host.with_name('workflow-batch' + self.host.suffix).write_bytes(self.signature + b'changed')
            return stdout, stderr

        self.alter = drift
        result, output, _ = self.cli('--suite', 'replay', '--previous-replay', self.previous_replay)
        self.assertEqual(result, 1)
        summary = json.loads(output)
        self.assertEqual(summary['replay_cross_version'], 'failed')
        self.assertFalse(summary['programs_unchanged'])
        self.assertEqual([phase.name for phase in self.commands], ['s720-packet'])



    def test_replay_report_has_independent_baseline_and_terminal_evidence(self):
        self.replay_version = '5.51.0'
        result, output, _ = self.cli('--suite', 'replay', '--previous-report', self.previous_report,
                                     '--previous-replay', self.previous_replay)
        self.assertEqual(result, 0)
        self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY + REPORT)
        self.assertEqual(len(self.commands), 9)
        stages = {phase.name: phase for phase in self.commands}
        report, dispute, relay = (stages[name] for name in ('s722-replay', 's722-dispute', 's722-relay'))
        reserved = stages['replay-reserved-tests']
        self.assertEqual(reserved.command[-1], self.checks / 'test_reserved_replay.py')
        self.assertEqual(reserved.test_count, 11)
        unit = stages['replay-relay-tests']
        self.assertEqual(unit.command[-1], self.checks / 'test_replay_relay.py')
        self.assertEqual(unit.test_count, 11)
        start = stages['replay-start-tests']
        self.assertEqual(start.command[-1], self.checks / 'test_replay_start.py')
        self.assertEqual(start.test_count, 6)
        self.assertIn(self.previous_report, self.versions)
        self.assertIn(self.previous_replay, self.versions)
        self.assertEqual(relay.command[-4:], (self.host, self.fixture, '--expected-version', self.replay_version))
        self.assertNotIn(self.previous_report, relay.command)
        self.assertIn(self.previous_report, report.command)
        self.assertNotIn(self.previous_report, dispute.command)
        self.assertNotIn(self.previous_report, self.commands[0].command)
        summary = json.loads(output)
        self.assertEqual(summary['report_cross_version'], 'passed')
        self.assertEqual(summary['replay_cross_version'], 'passed')

    def test_report_requires_inflight_dispute_marker_on_new_host_only(self):
        self.replay_version = '5.51.3'
        options = ('--suite', 'replay', '--previous-report', self.previous_report)
        result, _, _ = self.cli(*options)
        self.assertEqual(result, 0)
        dispute = next(phase for phase in self.commands if phase.name == 's722-dispute')
        marker = 'PASS S7.22o 5.51.3: disputed in-flight work receipt preserved without another claim'
        self.assertTrue(dispute.exact_markers)
        self.assertIn(marker, dispute.markers)

        def omit(phase, stdout, stderr):
            if phase.name == 's722-dispute':
                stdout = '\n'.join(line for line in stdout.splitlines() if line != marker) + '\n'
            return stdout, stderr

        self.commands.clear()
        self.alter = omit
        result, output, _ = self.cli(*options)
        self.assertEqual(result, 1)
        failed = [phase['phase'] for phase in json.loads(output)['phases'] if not phase['passed']]
        self.assertEqual(failed, ['s722-dispute'])

        self.commands.clear()
        self.replay_version = '5.51.2'
        result, _, _ = self.cli(*options)
        self.assertEqual(result, 0)
        dispute = next(phase for phase in self.commands if phase.name == 's722-dispute')
        self.assertTrue(all('S7.22o' not in line for line in dispute.markers))

    def test_report_baseline_rejects_old_host_wrong_version_and_alias(self):
        for host_version, baseline_version, baseline, suite in (
            ('5.50.0', '5.50.0', self.previous_report, 'replay'),
            ('5.51.0', '5.49.0', self.previous_report, 'replay'),
            ('5.51.0', '5.50.0', self.host, 'replay'),
            ('5.51.0', '5.50.0', 'relative/workflow', 'replay'),
            ('5.51.0', '5.50.0', self.previous_report, 'repair'),
        ):
            with self.subTest(host_version=host_version, baseline_version=baseline_version, suite=suite):
                self.replay_version, self.report_version = host_version, baseline_version
                result, _, _ = self.cli('--suite', suite, '--previous-report', baseline)
                self.assertEqual(result, 2)
                self.assertEqual(self.commands, [])
        self.replay_version, self.report_version = '5.51.0', '5.50.0'
        self.previous_report.write_bytes(self.host.read_bytes())
        result, _, _ = self.cli('--suite', 'replay', '--previous-report', self.previous_report)
        self.assertEqual(result, 2)
        self.assertEqual(self.commands, [])

    def test_replay_report_rejects_extra_output_and_baseline_drift_before_dispute(self):
        self.replay_version = '5.51.0'
        original = self.previous_report.read_bytes()
        for damaged in ('duplicate', 'stderr', 'baseline'):
            with self.subTest(damaged=damaged):
                self.commands.clear()
                self.previous_report.write_bytes(original)

                def alter(phase, stdout, stderr):
                    if phase.name != 's722-replay':
                        return stdout, stderr
                    if damaged == 'duplicate':
                        return stdout + stdout.splitlines()[-1] + '\n', stderr
                    if damaged == 'stderr':
                        return stdout, PRIVATE + '\n'
                    self.previous_report.write_bytes(original + b'changed')
                    return stdout, stderr

                self.alter = alter
                result, output, _ = self.cli('--suite', 'replay', '--previous-report', self.previous_report)
                self.assertEqual(result, 1)
                self.assertEqual(json.loads(output)['report_cross_version'], 'failed')
                self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY + REPORT[:1])

    def test_report_status_is_independent_of_dispute_and_skips_after_prior_failure(self):
        self.replay_version = '5.51.0'
        self.exit_fail = 's722-dispute'
        result, output, _ = self.cli('--suite', 'replay', '--previous-report', self.previous_report)
        self.assertEqual(result, 1)
        self.assertEqual(json.loads(output)['report_cross_version'], 'passed')
        self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY + REPORT[:2])
        self.commands.clear()
        self.exit_fail = 's720-replay'
        result, output, _ = self.cli('--suite', 'replay', '--previous-report', self.previous_report)
        self.assertEqual(result, 1)
        self.assertNotEqual(json.loads(output)['report_cross_version'], 'passed')
        self.assertEqual(tuple(phase.name for phase in self.commands), REPLAY[:2])


    def test_pages_are_last_and_use_actual_host_version_with_existing_baselines(self):
        result, output, _ = self.cli('--suite', 'recovery', '--previous', self.previous,
                                     '--previous-pr', self.previous_pr)
        self.assertEqual(result, 0)
        self.assertEqual(tuple(phase.name for phase in self.commands), RECOVERY)
        unit, live = self.commands[-2:]
        self.assertEqual(Path(unit.command[-1]).name, 'test_pr_pages.py')
        self.assertEqual(Path(live.command[-4]).name, 's716_pages.py')
        self.assertEqual(live.command[-3:], (self.host, '--expected-version', NEW_VERSION))
        self.assertNotIn(self.previous, live.command)
        self.assertNotIn(self.previous_pr, live.command)
        summary = json.loads(output)
        self.assertEqual(summary['cross_version'], 'passed')
        self.assertEqual(summary['pr_cross_version'], 'passed')
        for flags, expected in [((), LEGACY), (('--suite', 'continuity'), CONTINUITY),
                                (('--suite', 'repair'), REPAIR), (('--suite', 'replay'), REPLAY)]:
            with self.subTest(flags=flags):
                self.commands.clear()
                result, _, _ = self.cli(*flags)
                self.assertEqual(result, 0)
                self.assertEqual(tuple(phase.name for phase in self.commands), expected)

    def test_missing_pages_scripts_fail_recovery_preflight_only(self):
        entry = self.checks / 's713_backend.py'
        entry.touch()
        for name in (*runner.CONTINUITY_SCRIPTS, *runner.CONTINUITY_DEPENDENCIES,
                     *runner.RECOVERY_SCRIPTS, *runner.RECOVERY_DEPENDENCIES):
            (self.checks / name).touch()
        for name in ('test_pr_pages.py', 's716_pages.py', 'pr_audit.py'):
            with self.subTest(name=name), patch.object(runner, '__file__', str(entry)):
                path = self.checks / name
                self.assertEqual(runner.checks_directory(continuity=True, recovery=True), self.checks)
                path.unlink()
                try:
                    with self.assertRaisesRegex(ValueError, 'Required sibling recovery check scripts'):
                        runner.checks_directory(continuity=True, recovery=True)
                    self.assertEqual(runner.checks_directory(continuity=True), self.checks)
                finally:
                    path.touch()

    def test_pages_reject_forged_success_missing_tests_and_wrong_line_order(self):
        for defect, failed in [('wrong-count', 'pr-pages-tests'), ('skipped', 'pr-pages-tests'),
                               ('old-sweep-count', 'pr-sweep-tests'),
                               ('pre-resume-sweep-count', 'pr-sweep-tests'),
                               ('missing-init', 's716-pages'), ('wrong-order', 's716-pages'),
                               ('extra-success', 's716-pages'), ('old-marker-i', 's716-pages'),
                               ('old-marker-k', 's716-pages'), ('old-marker-o', 's716-pages'),
                               ('old-marker-p', 's716-pages')]:
            with self.subTest(defect=defect):
                self.commands.clear()

                def alter(phase, stdout, stderr):
                    if phase.name != failed:
                        return stdout, stderr
                    if defect == 'wrong-count':
                        return stdout, stderr.replace('.' * 14, '.' * 9).replace('Ran 14 tests', 'Ran 9 tests')
                    if defect in ('old-sweep-count', 'pre-resume-sweep-count'):
                        count = 9 if defect == 'old-sweep-count' else 14
                        return stdout, stderr.replace('.' * 19, '.' * count).replace(
                            'Ran 19 tests', f'Ran {count} tests')
                    if defect == 'skipped':
                        return stdout, 's' + stderr[1:].replace('OK', 'OK (skipped=1)')
                    startup, marker = stdout.splitlines(keepends=True)
                    if defect == 'missing-init':
                        return marker, stderr
                    if defect == 'wrong-order':
                        return marker + startup, stderr
                    if defect == 'old-marker-i':
                        return startup + 'S7.16i 通过 · 33 条历史按双号分页，冷启后查到末条冲突，无重发\n', stderr
                    if defect == 'old-marker-k':
                        return startup + 'S7.16k 通过 · 双进程按页接续，冷启后核齐 33 条并保留末条冲突，无重发\n', stderr
                    if defect == 'old-marker-p':
                        return startup + 'S7.16p 通过 · 分页落盘冷启保留冲突，未决窗口先查 32 条，冷启只确认末条，无重发\n', stderr
                    if defect == 'old-marker-o':
                        return startup + 'S7.16o 通过 · 首批落盘后中断，冷启仅查末条，核齐 33 条并保留冲突，无重发\n', stderr
                    return stdout + marker, stderr

                self.alter = alter
                result, output, _ = self.cli('--suite', 'recovery')
                self.assertEqual(result, 1)
                phases = json.loads(output)['phases']
                self.assertEqual(len(phases), 24)
                self.assertEqual([row['phase'] for row in phases if not row['passed']], [failed])


    def test_relay_requires_all_unit_groups_and_exact_pilot_markers(self):
        self.replay_version = '5.51.0'
        cases = (
            ('nine-tests', 'replay-relay-tests'), ('ten-relay-tests', 'replay-relay-tests'),
            ('ten-tests', 'replay-reserved-tests'),
            ('five-tests', 'replay-start-tests'),
            ('wrong-marker', 's722-relay'),
            ('missing-guard-marker', 's722-relay'),
            ('missing-start-marker', 's722-relay'),
            ('missing-follow-marker', 's722-relay'),
            ('missing-result-ready-marker', 's722-relay'),
        )
        for defect, failed in cases:
            with self.subTest(defect=defect, failed=failed):
                self.commands.clear()

                def alter(phase, stdout, stderr):
                    if defect == 'five-tests' and phase.name == failed:
                        return stdout, stderr.replace('......', '.....').replace('Ran 6 tests', 'Ran 5 tests')
                    if defect in ('nine-tests', 'ten-relay-tests') and phase.name == failed:
                        count = 9 if defect == 'nine-tests' else 10
                        return stdout, stderr.replace('.' * 11, '.' * count).replace('Ran 11 tests', f'Ran {count} tests')
                    if defect == 'ten-tests' and phase.name == failed:
                        return stdout, stderr.replace('.' * 11, '.' * 10).replace('Ran 11 tests', 'Ran 10 tests')
                    if defect == 'wrong-marker' and phase.name == REPORT[-1]:
                        return stdout.replace('matched pending', 'matched confirmed'), stderr
                    if defect == 'missing-guard-marker' and phase.name == REPORT[-1]:
                        lines = stdout.splitlines(keepends=True)
                        return ''.join(lines[:1] + lines[2:]), stderr
                    if defect == 'missing-start-marker' and phase.name == REPORT[-1]:
                        lines = stdout.splitlines(keepends=True)
                        return ''.join(lines[:2] + lines[3:]), stderr
                    if defect == 'missing-follow-marker' and phase.name == REPORT[-1]:
                        lines = stdout.splitlines(keepends=True)
                        return ''.join(lines[:3] + lines[4:]), stderr
                    if defect == 'missing-result-ready-marker' and phase.name == REPORT[-1]:
                        return ''.join(stdout.splitlines(keepends=True)[:4]), stderr
                    return stdout, stderr

                self.alter = alter
                result, output, _ = self.cli('--suite', 'replay', '--previous-report', self.previous_report)
                self.assertEqual(result, 1)
                self.assertEqual(json.loads(output)['report_cross_version'], 'passed')
                executed = REPLAY + REPORT[:REPORT.index(failed) + 1]
                self.assertEqual(tuple(phase.name for phase in self.commands), executed)
                self.assertEqual([row['phase'] for row in json.loads(output)['phases']
                                  if row['started'] and not row['passed']], [failed])

    def test_relay_dependency_required_only_for_report_comparison(self):
        entry = self.checks / 's713_backend.py'
        entry.touch()
        for name in (*runner.REPLAY_SCRIPTS, *runner.REPLAY_DEPENDENCIES,
                     *runner.REPORT_SCRIPTS, *runner.REPORT_DEPENDENCIES):
            (self.checks / name).touch()
        with patch.object(runner, '__file__', str(entry)):
            for name in ('test_replay_relay.py', 'test_reserved_replay.py', 'test_replay_start.py',
                         's722_relay.py', 'repair_replay_relay.py', 'repair_replay_start.py', 'repair_replay_follow.py', 's76.py'):
                with self.subTest(name=name):
                    path = self.checks / name
                    self.assertEqual(runner.checks_directory(replay=True, replay_reports=True), self.checks)
                    path.unlink()
                    try:
                        with self.assertRaises(ValueError):
                            runner.checks_directory(replay=True, replay_reports=True)
                        self.assertEqual(runner.checks_directory(replay=True), self.checks)
                    finally:
                        path.touch()

            entry_only = self.checks / 's4_mcp.py'
            entry_only.unlink(missing_ok=True)
            self.assertFalse(entry_only.exists())
            self.assertEqual(runner.checks_directory(replay=True, replay_reports=True), self.checks)

if __name__ == '__main__':
    unittest.main()
