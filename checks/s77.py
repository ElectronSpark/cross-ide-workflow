"""Isolated local workbench. Never point these tests at a running service."""
import argparse
from functools import partial
from hashlib import sha256
from pathlib import Path
import re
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


DEFAULT_VERSION = '5.30.0'


def catalog(p, *, expected_version=DEFAULT_VERSION):
    assert p.status()['version'] == expected_version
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


def grant(p, name, jobs, want=200, **extras):
    spec=dict(pool=name,generation=1,jobs=jobs,phases=['work'],actions=['use'],units=1,
              until=int(time.time())+600,delegate=False,evidence='isolated mandate')
    return send(p,'grant',want,scope={**spec,**extras})


def delegation(p):
    p.action('new',title='A',detail='S7-A1')
    p.action('new',title='B',detail='S7-A2')
    send(p,'register',**pool('builder',3,aliases=['compile']))
    at=int(time.time())+800
    grant(p,'builder',[1,2],units=3,until=at,delegate=True)
    grant(p,'compile',[1],parent=1,units=2)
    for change in [dict(units=2),dict(actions=['write']),dict(until=at+1),dict(generation=2)]:
        grant(p,'builder',[2],409,parent=1,**change)
    grant(p,'builder',[2],parent=1)
    assert [g['remaining'] for g in model(p)['grants']]==[0,2,1]
    send(p,'revoke',id=1,reason='stop')
    assert not any(g['valid'] for g in model(p)['grants'])
    grant(p,'builder',[1])
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert not any(g['valid'] for g in model(p)['grants']) and not calls(p)
    print('B: shared parent budget, no widening, cascading revoke and no carryover')

def need(*names,kind='all',count=0,units=1,**extras):
    return dict(kind=kind,pools=list(names),count=count,units=units,unit='slot',action='use',
                exclusive=False,**extras)


def requires(p,job,*needs,phase='work',version=0,want=200):
    return send(p,'require',want,job=job,phase=phase,needs=list(needs),version=version)


def dependency(p):
    p.action('new',title='A',detail='S7-A1')
    requires(p,1,need('alt'),need('later',kind='optional'))
    d=model(p)['dependencies']
    assert len(d['current'])==1 and d['reverse']['alt'][0]['status']=='unregistered'
    send(p,'register',**pool('first',aliases=['alt']))
    assert model(p)['dependencies']['reverse']['first'][0]['status']=='permission'
    requires(p,1,need('first','alt'),version=1,want=409)
    requires(p,1,need('alt',units=2),version=1,want=409)
    grant(p,'first',[1])
    assert model(p)['dependencies']['current'][0]['ready']
    requires(p,1,need('new','alt','later',kind='n',count=2),version=1)
    requires(p,1,need('second'),phase='check')
    d=model(p)['dependencies']
    assert not d['current'][0]['ready'] and not d['reverse']['second'][0]['current']
    assert not d['current'][0]['selected'] and len(d['history'])==3
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert model(p)['dependencies']['history']==d['history'] and not calls(p)
    print('C: unresolved dependencies, alias binding, quorum, stage history and reverse lookup')

from s77_admit import admission

from s77_wake import wake,wake_check

def timed(p):
    (p.work / 'release-first').touch()
    p.action('new',title='A',detail='S7-A1')
    send(p,'register',**pool('builder',online=False))
    requires(p,1,need('builder'))
    grant(p,'builder',[1])
    scoped_budget(p,3,groups=[1])
    until=int(time.time())+3
    body=request(p,'resource_center','resume_at',pool='builder',generation=1,at=until,reason='timer')
    p.call('team',body)
    assert p.call('team',body)['result']=={'replay':True}
    assert not calls(p)
    for _ in range(100):
        if len(calls(p))==3:
            break
        time.sleep(.12)
    assert len(calls(p))==3 and int(time.time())>=until
    final=wait_for(p, lambda s:s['items'][0]['state']=='acceptance','deadline')
    check_runs(p,final,1)
    c=model(p)
    assert not c['resumes'] and len([r for r in c['events'] if r['op']=='resumed'])==1
    assert len(c['leases'])==1 and c['consumed']==c['version']
    print('E: deadline once with browser closed')

from s77_recovery import expired,sealed

from s77_fair import priority,dependencies

from s77_repair import maintenance

# scenarios


def checked_scenario(p, example, *, exe, digest, expected_version):
    original_start = p.start

    def check_host():
        status = p.status()
        assert status['mode'] == 'pilot' and status['pid'] == p.p.pid
        assert status['version'] == expected_version, (status['version'], expected_version)
        assert status['build'] == digest[:12]
        assert p.exe.resolve(strict=True) == exe and sha256(exe.read_bytes()).hexdigest() == digest

    def checked_start():
        original_start()
        check_host()

    check_host()
    p.start = checked_start
    try:
        example(p)
    finally:
        p.start = original_start


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--expected-version', default=DEFAULT_VERSION, metavar='X.Y.Z')
    args = parser.parse_args()
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version):
        parser.error('--expected-version must be X.Y.Z')
    exe, fixture = args.exe.resolve(strict=True), args.fixture.resolve(strict=True)
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Requires checks/s7_fixture.rs and assertions')
    digest = sha256(exe.read_bytes()).hexdigest()
    for example in [
        partial(catalog, expected_version=args.expected_version), delegation, dependency,
        admission, wake, wake_check, timed, expired, sealed, priority, dependencies, maintenance,
    ]:
        trial(exe, fixture, digest, partial(
            checked_scenario, example=example, exe=exe, digest=digest,
            expected_version=args.expected_version,
        ))
