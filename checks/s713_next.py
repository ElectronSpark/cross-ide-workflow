"""Plan or explicitly delegate one offline acceptance rerun."""
from hashlib import sha256
import os
from pathlib import Path
import stat
import sys

import s713_set as evidence

backend = evidence.backend

BASELINES = {
    'recovery': ('previous', 'previous_pr'),
    'repair': ('previous_repair',),
    'replay': ('previous_replay', 'previous_report'),
}


def _pin_inputs(programs):
    pins = tuple((name, backend.binary(backend.isolated(evidence._local_path(path)),
                                       synthetic=name == 'fixture'))
                 for name, path in sorted(programs.items()))
    scripts = []
    for group in BASELINES:
        flags = dict(continuity=group == 'recovery', recovery=group == 'recovery',
                     repair=group == 'repair', replay=group == 'replay',
                     replay_reports=group == 'replay')
        checks = backend.checks_directory(**flags)
        scripts.append(backend.script_digest(checks, backend.selected_scripts(**flags)))
    return pins, tuple(scripts)


def _report_stamp(value):
    """Pin even malformed report bytes without parsing or following redirects."""
    def stamp(path):
        info = path.lstat()
        return (info.st_dev, info.st_ino, info.st_mode, info.st_size,
                info.st_mtime_ns, info.st_ctime_ns)

    try:
        path = backend.isolated(evidence._local_path(value))
        before = stamp(path)
    except FileNotFoundError:
        return None
    # Oversize reports already fail evaluate. A full hash would defeat its bound.
    try:
        backend.expect(path, stat.S_ISREG)
    except backend.InvalidInput:
        return before, None
    if before[3] > evidence.MAX_REPORT:
        return before, None
    with path.open('rb') as stream:
        raw = stream.read(evidence.MAX_REPORT + 1)
    backend.require(len(raw) <= evidence.MAX_REPORT and stamp(path) == before,
                    'acceptance report changed while reading')
    return before, sha256(raw).hexdigest()


def _command(programs, reports, suite, destination):
    paths = {name: backend.isolated(evidence._local_path(path))
             for name, path in programs.items()}
    old = {evidence._local_path(path) for path in reports.values()}
    host = paths['host']
    name = 'workflow.exe' if os.name == 'nt' else 'workflow'
    backend.require(host.name.casefold() == name and all(
        paths[role] == host.with_name(f'workflow-{role}{host.suffix}') for role in ('batch', 'lab')),
        'invalid acceptance host or sidecar paths')
    entry = backend.isolated(evidence._local_path(Path(backend.__file__).absolute()))
    backend.expect(entry, stat.S_ISREG)
    target = backend.report_destination(evidence._local_path(destination), entry.parent)
    backend.require(target not in old and target not in paths.values(), 'acceptance report path must be new')
    baseline = tuple(part for key in BASELINES[suite]
                     for part in ('--' + key.replace('_', '-'), str(paths[key])))
    argv = (sys.executable, '-I', '-B', '-X', 'utf8', str(entry), str(host), str(paths['fixture']),
            '--suite', suite, '--report', str(target), *baseline)
    return argv, target


def next_suite(programs, reports, *, version, destination, launch=None):
    """Select one group and optionally invoke a caller-owned launcher once.

    Keep original reports and use a new destination for each authorized run.
    The result identifies the group; the caller retains the new report path.
    """
    backend.require(launch is None or callable(launch), 'invalid acceptance launcher')
    keys = set().union(*evidence.PROGRAMS.values())
    backend.require(evidence._shape(programs, keys) and evidence._shape(reports, BASELINES.keys()),
                    'invalid acceptance input map')
    source_programs, source_reports = dict(programs), dict(reports)
    initial_pins = _pin_inputs(source_programs)
    original_reports = {name: _report_stamp(path) for name, path in source_reports.items()}

    def require_stable(result):
        for group, codes in result['reasons'].items():
            backend.require(not any(code.endswith('_changed') for code in codes)
                            and ('malformed_report' not in codes or original_reports[group] is None),
                            'acceptance report needs original evidence review')

    def unchanged():
        backend.require(programs == source_programs and reports == source_reports
                        and _pin_inputs(source_programs) == initial_pins
                        and {name: _report_stamp(path) for name, path in source_reports.items()}
                        == original_reports, 'acceptance inputs changed')

    current = evidence.evaluate(source_programs, source_reports, version=version)
    unchanged()
    require_stable(current)
    if current['consistent']:
        return dict(state='complete', suite=None, rerun=[])
    suite = current['rerun'][0]
    argv, target = _command(source_programs, source_reports, suite, destination)
    if launch is None:
        return dict(state='ready', suite=suite, rerun=current['rerun'])
    failure = None
    try:
        backend.require(type(code := launch(argv)) is int and code == 0,
                        "acceptance rerun did not complete")
    except BaseException as exc:
        failure = exc
        raise
    finally:
        try:
            unchanged()
        except (ValueError, OSError, TypeError) as drift:
            if failure is not None:
                raise drift from failure
            raise
    new_report = _report_stamp(target)
    result = evidence.evaluate(source_programs, dict(source_reports, **{suite: target}), version=version)
    unchanged()
    require_stable(result)
    backend.require(new_report is not None and new_report == _report_stamp(target)
                    and suite not in result['rerun']
                    and result['rerun'] == current['rerun'][1:],
                    'acceptance rerun evidence did not advance exactly one group')
    return dict(state='advanced', suite=suite, rerun=result['rerun'])
