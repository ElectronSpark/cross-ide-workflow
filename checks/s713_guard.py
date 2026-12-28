"""Keep a durable local intent for one explicitly delegated acceptance run."""
from hashlib import sha256
import json
import os
from pathlib import Path
import stat

import s713_next as planner

evidence = planner.evidence
backend = planner.backend
INTENT = 'intent.json'
REPORT = 'report.json'
FINISHED = 'finished.json'


def _wire(data):
    return json.dumps(data, sort_keys=True, separators=(',', ':'), allow_nan=False).encode('ascii')


def _digest(data):
    return sha256(_wire(data)).hexdigest()


def _save(path, data):
    with path.open('xb') as stream:
        stream.write(_wire(data))
        stream.flush()
        os.fsync(stream.fileno())
    if os.name != 'nt':
        fd = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def _record(path):
    pin = planner._report_stamp(path)
    backend.require(pin is not None and pin[1] is not None and pin[0][3] <= 4096,
                    'invalid guarded acceptance record')
    with path.open('rb') as stream:
        raw = stream.read(4097)
    backend.require(len(raw) <= 4096 and sha256(raw).hexdigest() == pin[1]
                    and planner._report_stamp(path) == pin, 'guarded acceptance record changed')
    value = json.loads(raw.decode('ascii'), object_pairs_hook=backend.unique_json_object,
                       parse_constant=evidence._invalid_constant)
    return value, pin


def _directory(directory, programs, reports):
    root = backend.isolated(evidence._local_path(directory))
    source = Path(backend.__file__).absolute().parent.parent
    backend.require(not root.is_relative_to(source) and not source.is_relative_to(root),
                    'guard directory overlaps check sources')
    for path in (*programs.values(), *reports.values()):
        path = evidence._local_path(path)
        backend.require(not path.is_relative_to(root) and not root.is_relative_to(path),
                        'guard directory overlaps acceptance input')
    backend.expect(root, stat.S_ISDIR)
    return root


def guarded_suite(programs, reports, *, version, directory, launch=None):
    """Guard one explicit run within a retained, dedicated single-writer directory.

    A report without a finished record cannot prove this launch returned success.
    Keep the entire original directory. A new directory has no launch history.
    """
    keys = set().union(*evidence.PROGRAMS.values())
    backend.require(evidence._shape(programs, keys)
                    and evidence._shape(reports, planner.BASELINES.keys())
                    and (launch is None or callable(launch)), 'invalid guarded acceptance inputs')
    root = _directory(directory, programs, reports)
    target = root / REPORT
    original_programs, original_reports = dict(programs), dict(reports)

    def binding():
        backend.require(programs == original_programs and reports == original_reports,
                        'guarded acceptance input maps changed')
        meta = _directory(root, programs, reports).lstat()
        backend.require(meta.st_ino != 0, 'guard directory has no physical identity')
        return _digest(dict(root=str(root), identity=[meta.st_dev, meta.st_ino],
                            programs={key: str(path) for key, path in programs.items()},
                            reports={key: [str(path), planner._report_stamp(path)]
                                     for key, path in reports.items()},
                            pins=planner._pin_inputs(programs)))

    bound = binding()

    def unchanged():
        backend.require(binding() == bound, 'guarded acceptance inputs changed')

    def names():
        current = {path.name for path in root.iterdir()}
        backend.require(current in (set(), {INTENT}, {INTENT, REPORT},
                                    {INTENT, REPORT, FINISHED}), 'unexpected guard directory files')
        return current

    def verified_rerun(suite):
        updated = dict(reports, **{suite: target})
        current = evidence.evaluate(programs, updated, version=version)
        unchanged()
        for group, codes in current['reasons'].items():
            backend.require(not any(code.endswith('_changed') for code in codes)
                            and ('malformed_report' not in codes
                                 or planner._report_stamp(updated[group]) is None),
                            'guarded acceptance reports changed or became unreadable')
        return current['rerun']

    entries = names()
    if entries:
        intent, intent_pin = _record(root / INTENT)
        backend.require(evidence._shape(intent, {'version', 'suite', 'inputs_sha256', 'rerun'})
                        and intent['version'] == version and intent['inputs_sha256'] == bound
                        and type(intent['suite']) is str and type(intent['rerun']) is list
                        and intent['rerun']
                        and intent['rerun'] == [key for key in planner.BASELINES if key in intent['rerun']]
                        and intent['suite'] == intent['rerun'][0], 'invalid guarded acceptance intent')
        suite = intent['suite']
        report_pin = planner._report_stamp(target) if REPORT in entries else None
        if REPORT in entries:
            backend.expect(target, stat.S_ISREG)
        if FINISHED not in entries:
            unchanged()
            backend.require(names() == entries and planner._report_stamp(root / INTENT) == intent_pin
                            and planner._report_stamp(target) == report_pin,
                            'guarded acceptance records changed')
            return dict(state='pending', suite=suite)
        finished, finished_pin = _record(root / FINISHED)
        backend.require(report_pin is not None and report_pin[1] is not None
                        and finished == dict(intent_sha256=intent_pin[1], report_sha256=report_pin[1]),
                        'invalid guarded acceptance completion')
        remaining = verified_rerun(suite)
        backend.require(remaining == intent['rerun'][1:]
                        and names() == entries and planner._report_stamp(root / INTENT) == intent_pin
                        and planner._report_stamp(root / FINISHED) == finished_pin
                        and planner._report_stamp(target) == report_pin,
                        'guarded acceptance completion no longer verifies')
        return dict(state='advanced', suite=suite, rerun=remaining)

    plan = planner.next_suite(programs, reports, version=version, destination=target)
    unchanged()
    backend.require(not names(), 'guard directory changed before reservation')
    if launch is None or plan['state'] == 'complete':
        return plan
    intent = dict(version=version, suite=plan['suite'], inputs_sha256=bound, rerun=plan['rerun'])
    expected, _ = planner._command(programs, reports, plan['suite'], target)
    intent_pin = None

    def send(argv):
        nonlocal intent_pin
        unchanged()
        backend.require(intent_pin is None and argv == expected and not names(),
                        'guarded acceptance plan changed')
        _save(root / INTENT, intent)
        recorded, intent_pin = _record(root / INTENT)
        unchanged()
        backend.require(recorded == intent and names() == {INTENT}
                        and planner._report_stamp(root / INTENT) == intent_pin,
                        'guarded acceptance intent changed before launch')
        return launch(argv)

    result = planner.next_suite(programs, reports, version=version, destination=target, launch=send)
    unchanged()
    report_pin = planner._report_stamp(target)
    backend.require(result == dict(state='advanced', suite=plan['suite'], rerun=plan['rerun'][1:])
                    and names() == {INTENT, REPORT} and intent_pin is not None
                    and planner._report_stamp(root / INTENT) == intent_pin
                    and report_pin is not None and report_pin[1] is not None,
                    'guarded acceptance completion is missing or changed')
    backend.require(verified_rerun(plan['suite']) == result['rerun']
                    and names() == {INTENT, REPORT}
                    and planner._report_stamp(root / INTENT) == intent_pin
                    and planner._report_stamp(target) == report_pin,
                    'guarded acceptance changed before recording completion')
    _save(root / FINISHED, dict(intent_sha256=intent_pin[1], report_sha256=report_pin[1]))
    return result
