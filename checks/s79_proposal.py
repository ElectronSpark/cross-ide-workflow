"""#75 isolated pilot. The fixture commits are confined to validation_trial's synthetic root.

python -I -B -X utf8 checks/s79_proposal.py EXE FIXTURE_EXE TOOLS_JSON
"""
from copy import deepcopy
from hashlib import sha256
from pathlib import Path
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import calls, native
import s79_retrieval as retrieval
import s79_validation as validation
import s79_workflow as workflow

CHECKS = ['identity', 'approval', 'receipt']


def read(p, op, *, actor=1, want=200, **body):
    data = dict(area='proposal_query', body=dict(op=op, **body))
    return p.call('team', data, actor, want).get('result')


def catalog(p):
    return read(p, 'catalog')


def preview(p, job=1, budget=3, checks=None, *, want=200):
    selection = {} if checks is None else dict(checks=checks)
    return read(p, 'preview', job=job, budget=budget, want=want, **selection)


def freeze_request(p, check, *, until=None):
    if until is None:
        until = int(time.time()) + 2700
    return request(p, 'proposal', 'freeze', job=check['job'], budget=check['budget'],
                   checks=check['checks'], preview=check['preview'], until=until, reason='synthetic approval')


def freeze(p, job=1, budget=3, checks=None):
    check = preview(p, job, budget, checks)
    assert check['ok'], check['issues']
    return p.call('team', freeze_request(p, check))['result']


def seed_reference(p, job=1, *, previous=None, allowed=None, summary='S7-A1 synthetic review'):
    return retrieval.publish(p, retrieval.note(p, summary), job=job,
                             allowed=CHECKS if allowed is None else allowed, previous=previous)


def setup(p, *, references=True):
    """A blank trusted synthetic pilot. No gateway grant and no validation authority."""
    assert p.synthetic and p.status()['mode'] == 'pilot' and not p.status()['items']
    p.action('new', title='S7-A1 synthetic review', detail='S7-A1')
    definition = workflow.catalog(p)['dynamic_example']
    version = workflow.publish(p, definition)
    check = workflow.binding(p, 1, version['id'], version['version'])
    assert check['ok'], check['issues']
    approval = workflow.write(p, 'approve', job=1, id=version['id'], version=version['version'],
                              digest=check['digest'], binding=check['binding'],
                              until=int(time.time()) + 7200, reason='synthetic process')['approval']
    row = workflow.bind(p, 1, version['id'], version['version'], approval)
    retrieval.write(p, 'configure', enabled=True)
    ref = seed_reference(p) if references else None
    return dict(job=1, id=version['id'], version=version['version'], instance=row['instance'], reference=ref)


def _denied(p, check, **body):
    req = freeze_request(p, check)
    req['body'].update(body)
    p.call('team', req, want=409)


def _clean(p):
    s = p.status()
    assert s['executor_seat']['state'] == 'free' and not calls(p)
    assert native(s)['pending'] is None and not native(s)['used']
    assert not list((p.path/'runs').iterdir()) and not validation.catalog(p)['runs']


def _restart(p):
    p.action('stop')
    assert p.p.wait(180) == 0
    p.start()


def guard_cases(p):
    info = setup(p, references=False)
    assert not validation.preview(p, 1)['ok']
    p.issue(4)
    read(p, 'catalog', actor=4, want=409)
    before = p.status()['revision']
    empty = preview(p)
    assert empty['ok'] and empty['mode'] == 'fixed' and not empty['refs'] and not empty['checks']
    assert not preview(p, checks=['identity'])['ok']
    assert p.status()['revision'] == before
    definition = workflow.catalog(p)['dynamic_example']
    invalid = deepcopy(definition)
    invalid['nodes'] = [n for n in invalid['nodes'] if n['kind'] != 'review']
    assert not workflow.preview(p, invalid, info['id'], info['version'])['ok']
    invalid = deepcopy(definition)
    next(n for n in invalid['nodes'] if n['kind'] == 'dynamic')['role'] = 'worker'
    assert not workflow.preview(p, invalid, info['id'], info['version'])['ok']
    reference = seed_reference(p)
    _denied(p, empty)
    check = preview(p)
    assert check['ok'] and check['mode'] == 'extra' and check['cost'] == 3
    assert check['fixed'] == validation.STEPS and set(check['checks']) == set(CHECKS)
    assert {n['kind'] for n in check['nodes']} == set(CHECKS) and all(n['after'] for n in check['nodes'])
    assert {r['id'] for r in check['refs']} == {reference['id']}
    assert not preview(p, checks=[])['ok']
    assert not preview(p, budget=2, checks=CHECKS)['ok']
    assert not preview(p, checks=['approval','approval'])['ok']
    assert not preview(p, checks=['exec'])['ok']
    read(p, 'preview', job=1, budget=3, refs=[reference], want=409)
    p.call('team', freeze_request(p, check), actor=4, want=409)
    for attack in [dict(fixed=['test']),dict(checks=['exec']),dict(checks=['receipt']),dict(nodes=[]),
                   dict(command='echo test'),dict(until=int(time.time())),dict(budget=2),dict(reason='')]:
        _denied(p, check, **attack)
    assert not catalog(p)['plans']
    req = freeze_request(p, check)
    proof = p.call('team', req)['result']
    assert p.call('team', req)['result'] == {'replay':True}
    plan, = catalog(p)['plans']
    assert plan['digest'] == proof['digest'] and plan['active'] and not plan['observations']
    assert plan['instance'] == info['instance'] and plan['fixed'] == validation.STEPS
    _clean(p)
    _restart(p)
    assert catalog(p)['plans'] == [plan]
    # Changing normal reference content must never silently swap frozen versions.
    newer = seed_reference(p, previous=reference, summary='S7-A1 revised reference', allowed=['identity'])
    row, = catalog(p)['plans']
    assert row['active'] and row['digest'] == proof['digest'] and row['refs'] == plan['refs']
    assert newer['revision'] > reference['revision']
    retrieval.write(p, 'quarantine', id=reference['id'], revision=reference['revision'])
    invalid, = catalog(p)['plans']
    assert not invalid['active'] and invalid['issues'] and not invalid['refs']
    assert not validation.preview(p, 1)['ok']
    _restart(p)
    again, = catalog(p)['plans']
    assert not again['active'] and again['digest'] == plan['digest'] and not again['refs']
    _clean(p)
    validation._stop(p)
    print('PASS over-budget, bypass, stale request, cold pinning, no material after withdrawal, no launches')


def fixed_case(p):
    setup(p, references=False)
    result = freeze(p)
    assert result['mode'] == 'fixed'
    frozen, = catalog(p)['plans']
    assert frozen['active'] and not frozen['checks'] and not frozen['nodes']
    assert frozen['fixed'] == validation.STEPS
    seed_reference(p)
    _restart(p)
    row, = catalog(p)['plans']
    assert row['active'] and row['mode'] == 'fixed' and row['digest'] == frozen['digest']
    assert validation.preview(p, 1)['ok']
    _clean(p)
    validation._stop(p)
    print('PASS no-hit fixed template and no silent replacement on later matches')


def exercise(p):
    setup(p)
    result = freeze(p)
    auth = validation.authorize(p, 1)
    job = validation.advance(p)
    run = validation.wait_result(p, auth)
    validation._check(run, True)
    frozen, = catalog(p)['plans']
    assert frozen['digest'] == result['digest'] and frozen['active']
    observation, = frozen['observations']
    assert observation['ticket'] == run['id'] and observation['run'] == job['run']
    assert set(observation['checks']) == set(CHECKS)
    assert [r[1] for r in calls(p)] == ['work', 'check', 'review']
    _restart(p)
    assert catalog(p)['plans'][0]['observations'] == [observation]
    validation._accept(p, job)
    assert p.status()['items'][0]['state'] == 'done' and len(calls(p)) == 3
    assert len(validation.catalog(p)['runs']) == 1
    validation._stop(p)
    print('PASS frozen extra evidence, fixed nine checks, original review operation, three synthetic calls')


if __name__ == '__main__':
    exe, fixture, tools = (Path(f).resolve(strict=True) for f in sys.argv[1:])
    print('host', sha256(exe.read_bytes()).hexdigest(), 'fixture', sha256(fixture.read_bytes()).hexdigest())
    for scenario in (guard_cases, fixed_case, exercise):
        with validation.validation_trial(exe, fixture, tools) as p:
            scenario(p)
