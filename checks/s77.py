"""Isolated local workbench. Never point these tests at a running service."""
from hashlib import sha256
from pathlib import Path
import sys
import time
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, native, trial, wait_for, calls, scoped_budget, check_runs


def model(p):
    return p.status()['team']['resource_center']


def send(p, op, want=200, actor=1, **fields):
    return p.call('team',request(p,'resource_center',op,**fields),actor,want).get('result')


def pool(name, capacity=1, online=True, **extra):
    return dict(name=name,capacity=capacity,unit='slot',mode='logical',online=online,evidence='fixture',**extra)


def catalog(p):
    assert not model(p)['pools']
    plan=p.status()['team']['portfolio']['rows']
    assert len([r for r in plan if r['id'].startswith('S77')])==10
    assert next(r for r in plan if r['id']=='S7D')['progress']=='planned'
    p.issue(4)
    assert 'resource_center' not in p.view(4)
    send(p,'register',409,4,**pool('slot'))
    body=request(p,'resource_center','register',**pool('builder',2,aliases=['build']))
    p.call('team',body)
    assert p.call('team',body)['result']=={'replay':True}
    p.call('team',dict(body,body=dict(body['body'],name='abc')),want=409)
    for bad in [pool('office-codex'),pool('build'),pool('x',aliases=['build']),pool('x',0),pool('X')]:
        send(p,'register',409,**bad)
    assert len(model(p)['pools'])==1 and model(p)['version']==1
    send(p,'status',pool='builder',generation=1,capacity=3,online=False,evidence='maintenance')
    send(p,'status',409,pool='builder',generation=1,capacity=3,online=True,evidence='stale')
    send(p,'register',**dict(pool('sample'),mode='observed',until=int(time.time())+60))
    send(p,'register',409,**dict(pool('unverified'),mode='controlled'))
    send(p,'register',**dict(pool('ttl'),mode='observed',until=int(time.time())+2))
    time.sleep(2.1)
    before=model(p)
    assert before['pools'][-1]['name']=='ttl' and not before['pools'][-1]['available']
    assert before['pools'][0]['generation']==2 and not before['pools'][0]['available']
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert model(p)==before and not calls(p)
    print('A: canonical identity, role, stale version, collisions, duplicate, cold open')


# scenarios


if __name__=='__main__':
    exe,fixture=(Path(s).resolve(strict=True) for s in sys.argv[1:])
    if not __debug__ or exe==fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Requires checks/s7_fixture.rs and assertions')
    for example in [catalog]:
        trial(exe,fixture,sha256(exe.read_bytes()).hexdigest(),example)
