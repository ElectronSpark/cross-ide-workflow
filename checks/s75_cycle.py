"""Run design intake with synthetic worker, clean-check and review processes.
python -I -B -X utf8 checks/s75_cycle.py WORKFLOW_EXE S7_FIXTURE_EXE
"""
import json
import sys
from hashlib import sha256
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s75 import designs, mutate
from s7_native import MARKER, calls, scoped_budget, trial, wait_for


def cycle(p, previous=None):
    def act(op, **kw):
        return mutate(p, op, id=1, revision=1, **kw)

    def current():
        return designs(p)[0]['versions'][-1]

    fields = dict(title='S7-A2', need='Design only', exclude='execution', criteria='C1 | no dispatch\nC2 | verify')
    proto = '<img src=x onerror=alert(1)>'
    case = dict(options=[dict(name=key, approach='candidate-S7-A2', tradeoffs='cost',
                             interfaces='api', prototype=proto) for key in ('Alpha', 'Beta')],
                chosen='Beta', recommendation='lower cost', risks='migration',
                steps=[dict(clause=k, work='draft '+k, test='probe '+k, expected='held',
                            evidence='record') for k in ('C2', 'C1')])
    escaped = json.dumps(json.dumps(case))[1:-1]
    (p.work / 'design-sample').write_text(escaped, encoding='ascii')
    mutate(p, 'create', source='TEST', **fields)
    act('request')
    scoped_budget(p, 3, groups=[1])
    state = wait_for(p, lambda s:s['items'][0]['state']=='acceptance','design verdict')
    job, = state['items']
    assert job['author'] != job['reviewer'] and job['review'].startswith('PASS')
    act('import', job=1, want=409)
    p.action('accept', id=1, attempt=job['attempt'], run=job['run'])
    original = p.status()['items']
    act('import', job=1)
    act('import', job=1, want=409)
    p.issue(20)
    assert 'design' not in p.view(20)
    act('feedback', option='Beta', note='change?', actor=20, want=409)
    act('feedback', option='Beta', note='change?')
    act('feedback', option='Beta', note='change?', want=409)
    proposal = current()['proposal']
    assert proposal['options'][0]['prototype'] == proto and proposal['job']==1
    assert len(proposal['feedback'])==1
    print('b: accepted original, no pre-accept import, bound feedback, controlled text, no duplicate')
    act('generate', digest='missing', want=409)
    signature = dict(job=1, option='Beta', digest=proposal['candidate_digest'],
                     reason='lower cost', resolution='no outstanding concern', clear=True)
    for bad in [dict(clear=False),dict(clear='true'),dict(option='Alpha'),dict(job=3),
                dict(digest='other'),dict(reason=''),dict(resolution='')]:
        act('freeze',want=409,**dict(signature,**bad))
    act('freeze',actor=20,want=409,**signature)
    p.action('pause')
    act('freeze',want=409,**signature)
    p.action('resume')
    assert 'baseline' not in current()
    act('freeze',**signature)
    frozen=current()['baseline']
    assert frozen['option']=='Beta' and frozen['run']==job['run'] and len(frozen['digest'])==64
    act('freeze',want=409,**signature)
    act('feedback', option='Alpha', note='late', want=409)
    if previous:
        def switch(executor):
            p.action('stop')
            assert p.p.wait(15)==0
            p.exe=executor
            p.start()
        act('generate',digest=frozen['digest'])
        assert current()['plan']['baseline']==frozen['digest']
        installed=p.exe
        switch(previous)
        assert p.status()['version']=='5.5.0'
        act('feedback',option='Beta',note='added by 5.5 after signature')
        switch(installed)
        assert 'plan' not in current() and 'baseline' not in current() and current()['disputed']==frozen
        assert len(current()['disputed']['feedback'])==1 and len(current()['proposal']['feedback'])==2
        act('freeze',want=409,**signature)
        act('generate',digest=frozen['digest'],want=409)
        print('Downgrade write detected, original signature preserved as disputed')
        return
    print('c: review linked to signed draft, stale binding denied, no implicit execution')
    digest=frozen['digest']
    act('generate',digest=digest,actor=20,want=409)
    act('generate',digest=proposal['candidate_digest'],want=409)
    p.action('pause')
    act('generate',digest=digest,want=409)
    p.action('resume')
    assert not current().get('plan')
    act('generate',digest=digest)
    plan=current()['plan']
    assert plan['job']==1 and plan['baseline']==digest and plan['option']=='Beta'
    assert plan['exclude']=='execution' and plan['state']=='awaiting_approval'
    assert [card['id'] for card in plan['cards']]==['D1-v1-C1','D1-v1-C2']
    for card,step in zip(plan['cards'],reversed(case['steps']),strict=True):
        assert step.items()<=card.items() and card['check_id']==card['id']+'-check'
        assert card['state']=='awaiting_approval' and card['clause']+' | '+card['criterion'] in fields['criteria']
    head=p.status()['revision']
    assert act('generate',digest=digest)['result']['unchanged']
    assert p.status()['revision']==head and current()['plan']==plan and p.status()['items']==original
    print('d: ordered pending drafts, exclusions and provenance intact, repeated generation has no effect')
    mutate(p, 'revise', id=1, revision=1, **dict(fields, criteria='C1 | changed\nC2 | verify\nC4 | new'), reason='exercise')
    assert not current().get('proposal') and not current().get('baseline')
    assert designs(p)[0]['versions'][0]['baseline']==frozen
    assert not current().get('plan') and designs(p)[0]['versions'][0]['plan']==plan
    act('generate',digest=digest,want=409)
    mutate(p, 'freeze', id=1, revision=2, want=409, **signature)
    assert designs(p)[0]['versions'][0]['proposal']==proposal
    act('feedback', option='Alpha', note='late', want=409)
    records=designs(p)
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert records==designs(p) and p.status()['items']==original and len(calls(p))==3
    print('History preserved across reopen, three fixture calls, no implementation job.')


if __name__=='__main__':
    exe, fixture=(Path(v).resolve(strict=True) for v in sys.argv[1:3])
    if not __debug__ or exe==fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Only a dedicated synthetic S7 fixture is permitted')
    digest=sha256(exe.read_bytes()).hexdigest()
    trial(exe,fixture,digest,cycle)
    if len(sys.argv)==4:
        previous=Path(sys.argv[3]).resolve(strict=True)
        trial(exe,fixture,digest,lambda p:cycle(p,previous))
