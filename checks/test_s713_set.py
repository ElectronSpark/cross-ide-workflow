"""Offline acceptance-set checks using synthetic report and program files."""
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import io
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import s713_backend as backend
import s713_set as runner


GROUPS = ('recovery', 'repair', 'replay')
VERSION = '5.51.3'
SCOPE = {
    'recovery': ('host', 'batch', 'lab', 'fixture', 'previous', 'previous_pr'),
    'repair': ('host', 'batch', 'fixture', 'previous_repair'),
    'replay': ('host', 'batch', 'fixture', 'previous_replay', 'previous_report'),
}
CROSS_FIELDS = {
    'recovery': dict(cross_version='passed', pr_cross_version='passed', previous_version=backend.PREVIOUS_VERSION),
    'repair': dict(repair_cross_version='passed', previous_repair_version=backend.PREVIOUS_REPAIR_VERSION),
    'replay': dict(replay_cross_version='passed', report_cross_version='passed',
                   previous_replay_version=backend.PREVIOUS_REPLAY_VERSION,
                   previous_report_version=backend.PREVIOUS_REPORT_VERSION),
}
REASONS = {
    'malformed_report', 'report_shape', 'candidate_version', 'program_digest', 'script_digest',
    'cross_version', 'phase_evidence', 'report_changed', 'inputs_changed',
}
PRIVATE = 'PRIVATE-SYNTHETIC-PROBE'


class AcceptanceSetTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.checks = self.root / 'checks'
        self.checks.mkdir()
        self.enterContext(patch.object(backend, '__file__', str(self.checks / 's713_backend.py')))
        self.enterContext(patch.object(subprocess, 'Popen', side_effect=AssertionError('acceptance must stay offline')))
        self.options = dict(recovery=dict(continuity=True, recovery=True), repair=dict(repair=True),
                            replay=dict(replay=True, replay_reports=True))
        for options in self.options.values():
            for name in backend.selected_scripts(**options):
                (self.checks / name).write_text(f'# synthetic {name}\n', encoding='ascii')

        ext = '.exe' if os.name == 'nt' else ''
        signature = b'MZ\0\0' if ext else b'\x7fELF'
        self.programs = {
            name: self.root / (('executor' if name == 'fixture' else name.replace('host', 'workflow')) + ext)
            for name in ('host', 'batch', 'lab', 'fixture')
        }
        for name in ('previous', 'previous_pr', 'previous_repair', 'previous_replay', 'previous_report'):
            self.programs[name] = self.root / name / ('workflow' + ext)
            self.programs[name].parent.mkdir()
        for name, file in self.programs.items():
            marker = backend.MARKER if name == 'fixture' else b''
            file.write_bytes(signature + name.encode('ascii') + marker)

        self.reports = {group: self.root / (group + '.json') for group in GROUPS}
        self.documents = {}
        for group in GROUPS:
            programs = {name: self.programs[name] for name in SCOPE[group]}
            pinned = {name: backend.binary(path, synthetic=name == 'fixture') for name, path in programs.items()}
            if group == 'recovery':
                phases = (backend.phases(self.checks, programs, pinned)
                          + backend.continuity_phases(self.checks, programs, pinned, VERSION)
                          + backend.recovery_phases(self.checks, programs, VERSION))
            elif group == 'repair':
                phases = backend.repair_phases(self.checks, programs, VERSION)
            else:
                phases = backend.replay_phases(self.checks, programs, VERSION)
            rows = [
                dict(phase=phase.name, started=True, exit_ok=True, evidence_ok=True,
                     programs_unchanged=True, scripts_unchanged=True, passed=True, seconds=0.125)
                for phase in phases
            ]
            scripts = backend.selected_scripts(**self.options[group])
            self.documents[group] = dict(
                suite=group, version=VERSION, sha256=pinned, phases=rows, programs_unchanged=True,
                scripts_sha256=backend.script_digest(self.checks, scripts), scripts_unchanged=True,
                passed=True, seconds=1, **CROSS_FIELDS[group],
            )
            self.write(group, self.documents[group])

    def write(self, group, document):
        self.reports[group].write_text(json.dumps(document, allow_nan=False), encoding='utf-8')

    def evaluate(self):
        result = runner.evaluate(self.programs, self.reports, version=VERSION)
        self.assertEqual(set(result), {'consistent', 'rerun', 'reasons'})
        self.assertIs(type(result['consistent']), bool)
        self.assertEqual(result['rerun'], [group for group in GROUPS if group in result['reasons']])
        for codes in result['reasons'].values():
            self.assertIs(type(codes), list)
            self.assertTrue(codes and all(code in REASONS for code in codes))
        public = json.dumps(result)
        self.assertNotIn(str(self.root), public)
        self.assertNotIn(PRIVATE, public)
        return result

    def expect_failures(self, expected):
        result = self.evaluate()
        self.assertFalse(result['consistent'])
        self.assertEqual(result['rerun'], list(expected))
        self.assertEqual(set(result['reasons']), set(expected))
        for group, code in expected.items():
            self.assertIn(code, result['reasons'][group])

    def test_current_reports_form_one_consistent_set(self):
        self.assertEqual(self.evaluate(), dict(consistent=True, rerun=[], reasons={}))

    def test_mixed_candidate_and_missing_report_have_stable_order(self):
        repair = deepcopy(self.documents['repair'])
        repair['version'] = '5.51.2'
        self.write('repair', repair)
        self.reports['recovery'].unlink()
        self.expect_failures(dict(recovery='malformed_report', repair='candidate_version'))

    def test_script_and_program_drift_require_only_affected_groups(self):
        (self.checks / 'repair_replay_follow.py').write_text(PRIVATE, encoding='ascii')
        self.expect_failures(dict(replay='script_digest'))
        self.programs['previous_pr'].write_bytes(self.programs['previous_pr'].read_bytes() + b'new')
        self.expect_failures(dict(recovery='program_digest', replay='script_digest'))
        self.programs['batch'].write_bytes(self.programs['batch'].read_bytes() + b'new')
        self.expect_failures(dict(recovery='program_digest', repair='program_digest', replay='program_digest'))

    def test_forged_success_does_not_override_phase_evidence(self):
        for name, mutate in (
            ('false-evidence', lambda phases: phases[0].update(evidence_ok=False)),
            ('integer-boolean', lambda phases: phases[0].update(started=1)),
            ('negative-time', lambda phases: phases[0].update(seconds=-1)),
            ('boolean-time', lambda phases: phases[0].update(seconds=True)),
            ('wrong-order', lambda phases: phases.reverse()),
            ('missing-row', lambda phases: phases.pop()),
            ('extra-marker', lambda phases: phases[0].update(marker=PRIVATE)),
        ):
            with self.subTest(name=name):
                replay = deepcopy(self.documents['replay'])
                mutate(replay['phases'])
                self.write('replay', replay)
                self.expect_failures(dict(replay='phase_evidence'))

    def test_group_program_set_and_cross_versions_are_checked(self):
        repair = deepcopy(self.documents['repair'])
        repair['sha256']['lab'] = self.documents['recovery']['sha256']['lab']
        self.write('repair', repair)
        replay = deepcopy(self.documents['replay'])
        replay['report_cross_version'] = 'skipped'
        self.write('replay', replay)
        self.expect_failures(dict(repair='program_digest', replay='cross_version'))
        self.write('repair', self.documents['repair'])
        replay = deepcopy(self.documents['replay'])
        replay['previous_report_version'] = backend.PREVIOUS_REPLAY_VERSION
        self.write('replay', replay)
        self.expect_failures(dict(replay='cross_version'))

    def test_duplicate_nonstandard_oversize_and_nonregular_reports_are_rejected(self):
        file = self.reports['repair']
        for raw in (
            '{"suite":"repair","suite":"repair"}',
            '{"seconds":NaN}',
            '{"seconds":Infinity}',
            '{"phases":[{"phase":"one","phase":"two"}]}',
        ):
            with self.subTest(raw=raw):
                file.write_text(raw, encoding='utf-8')
                self.expect_failures(dict(repair='malformed_report'))
        with file.open('wb') as output:
            output.truncate(runner.MAX_REPORT + 1)
        self.expect_failures(dict(repair='malformed_report'))
        file.unlink()
        file.mkdir()
        self.expect_failures(dict(repair='malformed_report'))

    def test_symlink_to_consistent_report_is_rejected(self):
        file = self.reports['repair']
        original = file.with_name('original.json')
        file.rename(original)
        try:
            file.symlink_to(original)
        except OSError:
            self.skipTest('temporary symlink creation unavailable')
        self.expect_failures(dict(repair='malformed_report'))

    def test_cli_invalid_arguments_do_not_leak_input_text(self):
        programs = {name: str(path) for name, path in self.programs.items() if name not in ('batch', 'lab')}
        reports = {name: str(path) for name, path in self.reports.items()}
        for host, extras in ((programs['host'], [PRIVATE]), ('.', [])):
            with self.subTest(argument='extra' if extras else 'host'):
                values = dict(programs, **reports, host=host, version=VERSION)
                argv = [str(self.root / PRIVATE)]
                for name, value in values.items():
                    argv.extend(('--' + name.replace('_', '-'), value))
                stdout, stderr = io.StringIO(), io.StringIO()
                with patch.object(sys, 'argv', argv + extras), redirect_stdout(stdout), redirect_stderr(stderr):
                    try:
                        code = runner.main()
                    except SystemExit as error:
                        code = error.code
                self.assertIs(type(code), int)
                self.assertNotEqual(code, 0)
                output = stdout.getvalue() + stderr.getvalue()
                self.assertNotIn(PRIVATE, output)
                self.assertNotIn(str(self.root), output)
                self.assertNotIn('Traceback', output)


if __name__ == '__main__':
    unittest.main()
