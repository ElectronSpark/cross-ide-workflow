"""Project read-only operator actions from a trusted Pilot repair plan."""

from copy import deepcopy

from batch_git import (
    MissingRevision, batch_id, check_report, digest64, normalized_batch, report_sha256, require,
    valid_issue,
)


ACTIONS = {
    'baseline': 'check_delta',
    'staged': 'review_staged',
    'conflict': 'resolve_conflict',
    'preserve': 'preserve',
}


def _same(actual, expected):
    """Compare JSON values without Python's bool/int or int/float coercion."""
    if type(actual) is not type(expected):
        return False
    if type(expected) is dict:
        return actual.keys() == expected.keys() and all(
            _same(actual[key], value) for key, value in expected.items()
        )
    if type(expected) is list:
        return len(actual) == len(expected) and all(
            _same(item, wanted) for item, wanted in zip(actual, expected)
        )
    return actual == expected


def _original(proof, issue):
    require(type(proof) is dict and proof.keys() == {'id', 'report'}, 'invalid proof')
    report = proof['report']
    digest = report_sha256(report)
    batch = normalized_batch(report['batch'])
    identity = batch_id(batch, report['suite'])
    observed = report['attempts']
    check_report(proof, batch, report['suite'], observed)
    require(report['diagnosis'] and valid_issue(issue, report)
            and any(row['outcome'] != 'passed' for row in observed),
            'diagnosed original fault required')
    return dict(id=identity, report_sha256=digest, issue=issue), report, batch


def handoff(proof, plan, inspections, *, issue):
    """Return advisory actions. The caller supplies the original issue and Pilot reply."""
    keys, report, batch = _original(proof, issue)
    identity, digest = keys['id'], keys['report_sha256']

    passed = set(report['passed'])
    excluded = set(report['excluded'])
    reproduce = {pr for group in report['diagnosis'] for pr in group}
    rows = [
        dict(pr=row['pr'], head=row['head'], jobs=row['jobs'],
             needs=[pr for pr in row['needs'] if pr not in passed],
             role='reproduce' if row['pr'] in reproduce else 'wait_dependency')
        for row in batch['changes'] if row['pr'] in excluded
    ]
    affected = {job for row in rows if row['pr'] in reproduce for job in row['jobs']}
    waiting = {job for row in rows for job in row['jobs']} - affected
    require(type(plan) is dict and 'linked' in plan, 'invalid repair plan')
    linked = plan['linked']
    require(linked is None or (
        type(linked) is dict and linked.keys() == {'next', 'source'}
        and type(linked['next']) is str and digest64(linked['next'])
        and linked['next'] != identity
        and type(linked['source']) is str and linked['source'] == 'controller_linked_evidence'
    ), 'invalid repair link')
    expected = dict(**keys, suite=report['suite'], tip=report['tip'], passed=report['passed'],
                    diagnosis=report['diagnosis'], affected=sorted(affected),
                    dependency_only=sorted(waiting), changes=rows, linked=linked)
    require(_same(plan, expected), 'plan does not match the original failure')

    require(type(inspections) is list, 'invalid inspections')
    states = {}
    for row in inspections:
        require(type(row) is dict and row.keys() == {'id', 'report_sha256', 'pr', 'tip', 'state'}
                and _same(row['id'], identity) and _same(row['report_sha256'], digest)
                and _same(row['tip'], report['tip'])
                and type(row['pr']) is int and row['pr'] in excluded and row['pr'] not in states
                and type(row['state']) is str and row['state'] in ACTIONS,
                'invalid or duplicate inspection')
        states[row['pr']] = row['state']

    changes = []
    for row in rows:
        state = states.get(row['pr'])
        if linked is not None:
            action = 'history'
        elif row['needs'] or row['role'] == 'wait_dependency':
            action = 'wait_dependency' if state is None else 'preserve'
        else:
            action = ACTIONS.get(state, 'inspect')
        changes.append(dict(pr=row['pr'], jobs=row['jobs'], needs=row['needs'], role=row['role'], action=action))
    return deepcopy(dict(**keys, linked=linked, diagnosis=report['diagnosis'],
                         affected=sorted(affected), dependency_only=sorted(waiting),
                         passed=report['passed'], tip=report['tip'], changes=changes))


def reconcile(proof, *, issue, query, inspect):
    """Read the latest plan and inspect only PRs eligible for direct review.

    Use only after all participating writers have stopped. Each inspection is
    a historical observation of one tree, not evidence of simultaneous
    stability across trees or clearance to resume work.
    """
    proof = deepcopy(proof)
    keys, _, _ = _original(proof, issue)

    def read():
        return query(dict(area='integration_query', body=dict(op='repair_plan', **keys)))

    initial = handoff(proof, read(), [], issue=issue)
    if initial['linked'] is not None:
        return initial
    inspections = []
    for row in initial['changes']:
        if row['action'] == 'inspect':
            try:
                observed = inspect(row['pr'])
            except MissingRevision as missing:
                observed = missing.inspection
                expected = dict(id=initial['id'], report_sha256=initial['report_sha256'],
                                pr=row['pr'], tip=initial['tip'], state='preserve')
                require(_same(observed, expected), 'missing revision must match its original evidence')
            if observed is not None:
                require(type(observed) is dict and _same(observed.get('pr'), row['pr']),
                        'inspection returned for a different PR')
                inspections.append(deepcopy(observed))
    return handoff(proof, read(), inspections, issue=issue)
