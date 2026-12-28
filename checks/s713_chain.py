"""Resume fixed-order offline acceptance using three retained guard directories."""
import s713_guard as guard

planner = guard.planner
evidence = guard.evidence
backend = guard.backend
GROUPS = tuple(planner.BASELINES)
ALLOWED = (set(), {guard.INTENT}, {guard.INTENT, guard.REPORT},
           {guard.INTENT, guard.REPORT, guard.FINISHED})


def _snapshot(roots):
    result = {}
    for group, root in roots.items():
        backend.expect(backend.isolated(root), guard.stat.S_ISDIR)
        meta = root.lstat()
        backend.require(meta.st_ino != 0, 'acceptance chain directory has no physical identity')
        names = {entry.name for entry in root.iterdir()}
        backend.require(names in ALLOWED, 'unexpected acceptance chain directory files')
        records = {}
        for name in names:
            backend.expect(root / name, guard.stat.S_ISREG)
            records[name] = planner._report_stamp(root / name)
            backend.require(records[name] is not None, 'acceptance chain record disappeared')
        result[group] = ((meta.st_dev, meta.st_ino), records)
    return result


def resume_chain(programs, reports, *, version, directories, launch=None):
    """Read original checkpoints, then optionally advance one group at most.

    Keep the original programs, reports and three directories under exclusive
    control. Each completed guard binds the same effective inputs on cold entry.
    """
    keys = set().union(*evidence.PROGRAMS.values())
    backend.require(evidence._shape(programs, keys) and evidence._shape(reports, set(GROUPS))
                    and evidence._shape(directories, set(GROUPS))
                    and (launch is None or callable(launch)), 'invalid acceptance chain inputs')
    roots = {group: guard._directory(directories[group], programs, reports) for group in GROUPS}
    for position, root in enumerate(roots.values()):
        backend.require(all(not root.is_relative_to(other) and not other.is_relative_to(root)
                            for other in list(roots.values())[:position]),
                        'acceptance chain directories overlap')
    original = _snapshot(roots)
    backend.require(len({identity for identity, _ in original.values()}) == len(GROUPS),
                    'acceptance chain directories alias')
    original_programs, original_reports = dict(programs), dict(reports)
    original_dirs = dict(directories)
    original_stamps = {group: planner._report_stamp(path) for group, path in reports.items()}

    initial_pins = planner._pin_inputs(programs)

    def unchanged(active=None, *, check_pins=False):
        snapshot = _snapshot(roots)
        backend.require(programs == original_programs and reports == original_reports
                        and directories == original_dirs
                        and (not check_pins or planner._pin_inputs(programs) == initial_pins)
                        and {key: planner._report_stamp(path) for key, path in reports.items()}
                        == original_stamps
                        and all(snapshot[key][0] == original[key][0]
                                and (key == active or snapshot[key][1] == original[key][1])
                                for key in GROUPS),
                        'acceptance chain inputs changed')

    current = evidence.evaluate(programs, reports, version=version)
    unchanged()
    for group, codes in current['reasons'].items():
        backend.require(not any(code.endswith('_changed') for code in codes)
                        and ('malformed_report' not in codes or original_stamps[group] is None),
                        'acceptance chain evidence needs review')
    effective = dict(reports)
    pending = list(current['rerun'])
    existing = [group for group in GROUPS if original[group][1]]
    backend.require(existing == pending[:len(existing)], 'acceptance chain has out-of-order records')
    for group in existing:
        observed = guard.guarded_suite(programs, effective, version=version, directory=roots[group])
        unchanged()
        backend.require(observed['suite'] == group, 'guard belongs to a different acceptance group')
        if observed['state'] == 'pending':
            backend.require(group == existing[-1], 'acceptance chain has records beyond a pending group')
            unchanged(check_pins=True)
            return observed
        backend.require(observed == dict(state='advanced', suite=group, rerun=pending[1:]),
                        'acceptance chain history no longer matches')
        pending.pop(0)
        effective[group] = roots[group] / guard.REPORT
    if not pending:
        unchanged(check_pins=True)
        return dict(state='complete', suite=None, rerun=[])
    group = pending[0]
    if launch is None:
        result = guard.guarded_suite(programs, effective, version=version, directory=roots[group])
        unchanged(check_pins=True)
        backend.require(result == dict(state='ready', suite=group, rerun=pending),
                        'acceptance chain plan changed')
        return result

    def send(argv):
        unchanged(group, check_pins=True)
        backend.require(argv[argv.index('--suite') + 1] == group, 'acceptance chain plan changed')
        return launch(argv)

    unchanged(check_pins=True)
    try:
        result = guard.guarded_suite(programs, effective, version=version,
                                     directory=roots[group], launch=send)
    finally:
        unchanged(group, check_pins=True)
    backend.require(result == dict(state='advanced', suite=group, rerun=pending[1:]),
                    'acceptance chain did not advance the selected group')
    return result
