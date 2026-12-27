"""S7.5 pilot. Only disposable workspaces. Never dispatch to a model."""
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4b_web import request


def mutate(p, op, *, want=200, actor=1, **fields):
    req = request(p, 'design', op, **fields)
    return p.call('team', req, actor, want)


def designs(p):
    return p.status()['team']['design']['records']


def verify(p):
    p.issue(42)
    assert not designs(p) and 'design' not in p.view(42)
    fields = dict(source='source-1', title='A', need='read only', exclude='writes', criteria='C1 | x\nC3 | check')
    mutate(p, 'create', actor=42, want=409, **fields)
    req = request(p, 'design', 'create', **fields)
    p.call('team', req)
    head = p.status()['revision']
    assert p.call('team', req)['result'] == {'replay': True}
    mutate(p, 'create', want=409, **fields)
    assert p.status()['revision'] == head
    first = designs(p)[0]['versions'][0]
    fields.pop('source')
    fields.update(id=1, revision=1, reason='change', criteria='C1 | x\nC2 | example')
    mutate(p, 'revise', **fields)
    fields['criteria'] = 'C4 | late'
    mutate(p, 'revise', want=409, **fields)
    fields.update(revision=2, criteria='C3 | retired')
    mutate(p, 'revise', want=409, **fields)
    fields.update(criteria='C1 | duplicate\nC1 | duplicate key')
    mutate(p, 'revise', want=409, **fields)
    for bad in ('C0 | none','C10000 | over','C2 | ' + '字'*200,'C2|' + '字'*197,
                '\n'.join('C%d | item'%i for i in range(1,22))):
        fields.update(criteria=bad)
        mutate(p, 'revise', want=409, **fields)
    mutate(p, 'create', source='other', title='A', need='another purpose', exclude='dev', criteria='C1 | same title')
    records = designs(p)
    assert len(records)==2 and records[0]['versions'][0] == first
    assert records[0]['versions'][1]['digest'] != first['digest']
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert designs(p) == records
    assert not p.status()['items'] and not list((p.path/'runs').iterdir())
    print('a: source dedup, 2 revisions, stale and retired rejected, replay, no dispatch, cold reopen')


def options(p):
    p.action('pause')
    mutate(p, 'create', title='Draft', source='design', need='a\\n- b', exclude='execute', criteria='C1 | safe')
    target = dict(id=1, revision=1)
    mutate(p, 'request', want=409, **target)
    p.action('resume')
    p.issue(90)
    mutate(p, 'request', actor=90, want=409, **target)
    mutate(p, 'request', **target)
    mutate(p, 'request', want=409, **target)
    raw = designs(p)[0]['versions'][0]
    assert raw['job'] == 1
    job, = p.status()['items']
    assert raw['digest'] in job['detail'] and raw['brief']==job['detail'] and job['attempt']==0
    mutate(p, 'freeze', job=1, clear=True, want=409, **target)
    mutate(p, 'import', job=1, want=409, **target)
    mutate(p, 'import', job=2, want=409, **target)
    mutate(p, 'feedback', option='A', note='<svg>', want=409, **target)
    assert not list((p.path/'runs').iterdir())
    print('b: single bound design order, no model, no unreviewed import, pause and separation')


if __name__ == '__main__':
    with trial(Path(sys.argv[1])) as host:
        verify(host)
    with trial(Path(sys.argv[1])) as host:
        options(host)
