"""Check whether three acceptance reports describe the same pinned artifacts."""
import argparse
from hashlib import sha256
import json
import math
from pathlib import Path, PureWindowsPath
import re
import stat
import sys

if __name__ == '__main__' and __package__ is None:
    sys.path.insert(0, str(Path(__file__).absolute().parent))

sys.dont_write_bytecode = True
import s713_backend as backend


COMMON = ('host', 'batch', 'fixture')
PROGRAMS = {
    'recovery': (*COMMON, 'lab', 'previous', 'previous_pr'),
    'repair': (*COMMON, 'previous_repair'),
    'replay': (*COMMON, 'previous_replay', 'previous_report'),
}
CROSS = {
    'recovery': dict(cross_version='passed', pr_cross_version='passed',
                     previous_version=backend.PREVIOUS_VERSION),
    'repair': dict(repair_cross_version='passed',
                   previous_repair_version=backend.PREVIOUS_REPAIR_VERSION),
    'replay': dict(replay_cross_version='passed', report_cross_version='passed',
                   previous_replay_version=backend.PREVIOUS_REPLAY_VERSION,
                   previous_report_version=backend.PREVIOUS_REPORT_VERSION),
}
FLAGS = {'started', 'exit_ok', 'evidence_ok', 'programs_unchanged', 'scripts_unchanged', 'passed'}
REPORT_FIELDS = {'suite', 'version', 'sha256', 'phases', 'programs_unchanged',
                 'scripts_sha256', 'scripts_unchanged', 'passed', 'seconds'}
MAX_REPORT = 1024 * 1024


def _shape(value, keys):
    return type(value) is dict and value.keys() == keys


def _elapsed(value):
    return (type(value) is int and value >= 0
            or type(value) is float and math.isfinite(value) and value >= 0)


def _invalid_constant(_):
    raise ValueError('invalid report constant')


def _local_path(value):
    path = Path(value)
    windows = PureWindowsPath(value)
    redirected = str(value).replace('\\', '/').startswith('//')
    backend.require(path.is_absolute() and not redirected and not windows.drive.startswith('\\'),
                    'expected local absolute evidence path')
    return path


def _report(path):
    full = backend.isolated(_local_path(path))

    def stamp():
        backend.expect(full, stat.S_ISREG)
        meta = full.lstat()
        return (meta.st_dev, meta.st_ino, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns)

    before = stamp()
    backend.require(before[2] <= MAX_REPORT, 'report size limit exceeded')
    with full.open('rb') as stream:
        raw = stream.read(MAX_REPORT + 1)
    backend.require(len(raw) <= MAX_REPORT and stamp() == before, 'report changed while reading')
    report = json.loads(raw.decode('utf-8'), object_pairs_hook=backend.unique_json_object,
                        parse_constant=_invalid_constant)
    return report, (before, sha256(raw).hexdigest())


def _context(group, programs, pins, version):
    recovery, repair, replay = (group == name for name in PROGRAMS)
    flags = dict(continuity=recovery, recovery=recovery, repair=repair, replay=replay,
                 replay_reports=replay)
    checks = backend.checks_directory(**flags)
    scripts = backend.selected_scripts(**flags)
    script_pin = backend.script_digest(checks, scripts)
    if recovery:
        phases = (*backend.phases(checks, programs, pins),
                  *backend.continuity_phases(checks, programs, pins, version),
                  *backend.recovery_phases(checks, programs, version))
    elif repair:
        phases = backend.repair_phases(checks, programs, version)
    else:
        phases = backend.replay_phases(checks, programs, version)
    return checks, scripts, script_pin, [phase.name for phase in phases]


def _problems(group, report, version, pins, script_pin, names):
    cross = CROSS[group]
    if not _shape(report, REPORT_FIELDS | cross.keys()):
        return ['report_shape']
    errors = []
    if report['suite'] != group:
        errors.append('report_shape')
    if report['version'] != version:
        errors.append('candidate_version')
    if report['sha256'] != pins or report['programs_unchanged'] is not True:
        errors.append('program_digest')
    if report['scripts_sha256'] != script_pin or report['scripts_unchanged'] is not True:
        errors.append('script_digest')
    if any(report[field] != expected for field, expected in cross.items()):
        errors.append('cross_version')
    rows = report['phases']
    if (report['passed'] is not True or not _elapsed(report['seconds'])
            or type(rows) is not list or len(rows) != len(names)
            or any(not _shape(row, FLAGS | {'phase', 'seconds'}) or row['phase'] != name
                   or not _elapsed(row['seconds']) or any(row[key] is not True for key in FLAGS)
                   for row, name in zip(rows, names))):
        errors.append('phase_evidence')
    return errors


def evaluate(programs, reports, *, version):
    """Compare bounded evidence without launching the tools or modifying files.

    The reports and declared host version come from the caller's trusted
    acceptance run. This verifies consistency, not authorship or freshness.
    """
    keys = set().union(*PROGRAMS.values())
    backend.require(_shape(programs, keys) and _shape(reports, PROGRAMS.keys()),
                    'invalid acceptance input map')
    backend.require(type(version) is str and re.fullmatch(
        r'(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}', version)
        and tuple(map(int, version.split('.'))) >= (5, 51, 0), 'invalid candidate version')
    try:
        paths = {name: backend.isolated(_local_path(programs[name])) for name in sorted(keys)}
        pins = {name: backend.binary(path, synthetic=name == 'fixture')
                for name, path in paths.items()}
        backend.require(len(set(pins.values())) == len(keys), 'expected distinct acceptance programs')
        groups = {group: {name: paths[name] for name in included}
                  for group, included in PROGRAMS.items()}
        group_pins = {group: {name: pins[name] for name in included}
                      for group, included in PROGRAMS.items()}
        contexts = {group: _context(group, group_paths, group_pins[group], version)
                    for group, group_paths in groups.items()}
    except (OSError, TypeError):
        raise ValueError('acceptance programs or check scripts unavailable') from None

    reasons, seen = {}, {}
    for group in PROGRAMS:
        _, _, script_pin, names = contexts[group]
        try:
            report, seen[group] = _report(reports[group])
        except (ValueError, TypeError, OSError, RecursionError):
            reasons[group] = ['malformed_report']
            continue
        errors = _problems(group, report, version, group_pins[group], script_pin, names)
        if errors:
            reasons[group] = errors

    stable = {name: backend.digest_matches(paths, pins, (name,)) for name in paths}
    for group in PROGRAMS:
        if group in seen:
            try:
                _, final = _report(reports[group])
            except (ValueError, TypeError, OSError, RecursionError):
                final = None
            if final != seen[group]:
                reasons.setdefault(group, []).append('report_changed')
        checks, scripts, script_pin, _ = contexts[group]
        if not all(stable[name] for name in groups[group]) or not backend.scripts_match(
                checks, scripts, script_pin):
            reasons.setdefault(group, []).append('inputs_changed')
    ordered = {group: reasons[group] for group in PROGRAMS if group in reasons}
    return dict(consistent=not ordered, rerun=list(ordered), reasons=ordered)


class _Parser(argparse.ArgumentParser):
    def error(self, _message):
        self.exit(2, 'invalid acceptance inputs\n')


def main():
    parser = _Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--version', required=True)
    manual = sorted(set().union(*PROGRAMS.values()) - {'batch', 'lab'})
    for name in (*manual, *PROGRAMS):
        parser.add_argument('--' + name.replace('_', '-'), required=True, type=Path)
    args = parser.parse_args()
    try:
        programs = {name: getattr(args, name) for name in manual}
        for name in ('batch', 'lab'):
            programs[name] = args.host.with_name(f'workflow-{name}{args.host.suffix}')
        reports = {group: getattr(args, group) for group in PROGRAMS}
        result = evaluate(programs, reports, version=args.version)
    except (ValueError, OSError, TypeError):
        print('invalid acceptance inputs', file=sys.stderr)
        return 2
    print(json.dumps(result))
    return 0 if result['consistent'] else 1


if __name__ == '__main__':
    sys.exit(main())
