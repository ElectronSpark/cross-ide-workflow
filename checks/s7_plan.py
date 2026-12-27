"""Exercise explicit links with a new pilot, never a live controller."""
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4b_web import request

def check(p):
    def view():
        return p.status()['team']['portfolio']

    def row():
        return next(r for r in view()['rows'] if r['id'] == 'S7A')

    def update(op, want=200, actor=1, **values):
        args = dict(plan='S7A', group=1, reason='pilot')
        args.update(values)
        return p.call('team', request(p,'portfolio',op,**args), actor, want)

    p.action('pause')
    assert row()['progress']=='planned'
    p.action('new',title='S7A',detail='- first\n- second')
    assert view()['unlinked']==[1] and view()['unfinished']==2
    assert row()['groups']==[]
    p.issue(28)
    update('attach',409,actor=28)
    assert 'portfolio' not in p.view(28)
    update('attach',409,plan='invalid')
    update('attach',409,group=2)
    update('attach',409,reason='')
    req=request(p,'portfolio','attach',group=1,plan='S7A',reason='test')
    p.call('team',req)
    rev=p.status()['revision']
    assert p.call('team',req)['result']=={'replay':True}
    assert row()['progress']=='active' and row()['groups']==[1]
    assert p.status()['revision']==rev
    update('attach',409)
    update('detach')
    assert len(row()['audit'])==2 and row()['progress']=='planned'
    update('attach')
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert len(row()['audit'])==3 and row()['groups']==[1] and view()['unlinked']==[]
    p.action('resume')
    p.team(1,'inbox_role',role=28,active=True,groups=['pilot'])
    p.issue(28)
    p.team(1,'inbox_send',mode='each',roles=[28],summary='ready',material='test',until=int(time.time())+3)
    p.team(28,'inbox_take',id=1)
    time.sleep(3.1)
    message=p.status()['team']['inbox']['messages'][0]
    assert message['archived'] and message['recipients'][0]['taken']
    assert not list((p.path/'runs').iterdir())
    print('S7a: explicit links, correction history, cold reopen, permissions, replay, read-only archival passed')

if __name__=='__main__':
    with trial(Path(sys.argv[1])) as host:
        check(host)
