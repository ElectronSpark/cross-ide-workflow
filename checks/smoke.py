"""One offline smoke command for real Git, workflow-batch, the queue and the Web UI."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import git, sha, integrate, provision, publish, revise
from s4_web import trial
from s4b_web import request
from s79_browser import browser
import s7_native as native


def save(work, name, value):
    (work/name).write_text(str(value)+'\n',encoding='ascii')
    git(work,'add',name)
    git(work,'commit','-q','-m','tested '+name)
    return git(work,'rev-parse','HEAD')


def exercise(root,engine):
    source=root/'source'
    source.mkdir()
    git(source,'init','-q','-b','main')
    for name in ['x','y','z','t','u']:
        base=save(source,name,2)
    lab=root/'parallel'
    repo=provision(source,lab,base,[1,2,3,4,5])
    check=root/'check.py'
    check.write_text("from pathlib import Path\nimport sys\n"
                     "x,y,z=[int(Path(n).read_text()) for n in 'xyz']\n"
                     "sys.exit(10 if x+y>10 or z>7 else 0)\n",encoding='utf8')
    pin=sha(check.read_bytes())
    barrier=threading.Barrier(5,timeout=15)

    def author(i):
        barrier.wait()
        head=save(lab/str(i),'xyztx'[i-1],[6,6,3,7,4][i-1])
        return dict(pr=i,jobs=[i],head=head,needs=[1] if i==4 else [])

    with ThreadPoolExecutor(max_workers=5) as pool:
        rows=list(pool.map(author,range(1,6)))

    def run(changes,commit=base,checker=check,suite=pin):
        return integrate(engine,repo,dict(base=commit,changes=changes),checker,suite=suite)

    good=run([rows[0],rows[2],rows[3]])
    assert good['report']['passed']==[1,3,4]
    assert not good['report']['diagnosis']
    # Kick off a fixed integration run beside an independent author on another worktree.
    start=root/'started'
    end=root/'finished'
    slow=root/'slow.py'
    slow.write_text("from pathlib import Path\nimport time\n"
                    "root=Path(__file__).parent\n(root/'started').touch()\n"
                    "for i in range(300):\n if (root/'finished').exists(): break\n time.sleep(.05)\n"
                    "else: raise SystemExit(3)\n"+check.read_text(),encoding='utf8')
    slow_pin=sha(slow.read_bytes())
    with ThreadPoolExecutor(max_workers=1) as pool:
        pending=pool.submit(run,rows[:4],base,slow,slow_pin)
        until=time.monotonic()+16
        while not start.exists() and time.monotonic()<until and not pending.done():
            time.sleep(.05)
        if pending.done():
            pending.result()
        assert start.exists() and not pending.done()
        save(lab/'5','u',8)
        end.touch()
        failure=pending.result()
    r=failure['report']
    assert r['diagnosis']==[[1,2]] and r['excluded']==[1,2,4] and r['passed']==[3]
    assert r['attempts'][-1]['outcome']=='passed'
    assert git(repo,'show',r['tip']+':z')=='3'
    conflict=run([rows[0],rows[2],rows[4]])
    assert conflict['report']['diagnosis']==[[1,5]]
    assert conflict['report']['attempts'][1]['outcome']=='conflict'
    assert conflict['report']['passed']==[3]
    for work in range(1,6):
        assert not git(lab/str(work),'status','--porcelain')
    assert git(lab/'1','rev-parse','HEAD')==rows[0]['head']
    assert git(source,'rev-parse','HEAD')==base and not git(source,'status','--porcelain')
    for mode in [2,10]:
        blocked=root/'blocked.py'
        blocked.write_text('raise SystemExit('+str(mode)+')',encoding='ascii')
        try:
            run(rows[:2],base,blocked,sha(blocked.read_bytes()))
        except ValueError:
            pass
        else:
            raise AssertionError('missing environment block')
    try:
        revise(repo,r,4,root/'not-ready')
    except ValueError:
        pass
    else:
        raise AssertionError('dependent must wait')
    repaired=[]
    for i in [1,2]:
        dest=root/('repair-'+str(i))
        assert revise(repo,r,i,dest)
        assert git(dest,'rev-parse','HEAD')==r['tip']
        repaired.append(dict(pr=i,jobs=[i],head=save(dest,'xy'[i-1],4)))
    ok=run(repaired,r['tip'])
    assert ok['report']['passed']==[1,2] and not ok['report']['excluded']
    assert git(repo,'show',ok['report']['tip']+':z')=='3'
    # Re-author the dependent on the verified old tip while retaining its prerequisite.
    dependent=root/'repair-4'
    git(repo,'worktree','add','-b','repair-dependent-4',str(dependent),r['tip'])
    assert git(dependent,'rev-parse','HEAD')==r['tip']
    recovered=repaired+[dict(pr=4,jobs=[4],head=save(dependent,'t',7),needs=[1])]
    new_heads={change['head'] for change in recovered}
    assert len(new_heads)==3 and new_heads.isdisjoint(change['head'] for change in rows)
    assert all(git(repo,'merge-base',r['tip'],head)==r['tip'] for head in new_heads)
    full=run(recovered,r['tip'],slow,slow_pin)
    report=full['report']
    assert report['batch']['base']==r['tip'] and report['suite']==r['suite']==slow_pin
    assert report['batch']['changes'][-1]['needs']==[1]
    assert report['passed']==[1,2,4] and not report['excluded'] and not report['diagnosis']
    assert all(attempt['outcome']=='passed' for attempt in report['attempts'])
    assert [git(repo,'show',report['tip']+':'+name) for name in 'xyzt']==['4','4','3','7']

    # Each negative is backed by a genuinely executed, registrable test report.
    partial=run(repaired,r['tip'],slow,slow_pin)
    wrong_suite=run(recovered,r['tip'])
    no_dependency=run(recovered[:-1]+[dict(recovered[-1],needs=[])],r['tip'],slow,slow_pin)
    assert partial['report']['passed']==[1,2] and partial['report']['suite']==slow_pin
    assert wrong_suite['report']['passed']==[1,2,4] and wrong_suite['report']['suite']!=slow_pin
    assert no_dependency['report']['passed']==[1,2,4] and no_dependency['report']['suite']==slow_pin

    print('PASS branch isolation, concurrent fixed suite, interaction, conflict, retry and repair')
    return good,failure,conflict,ok,(full,partial,wrong_suite,no_dependency)


def record(p,packet,want=200):
    msg=request(p,'integration','record',reason='synthetic',**packet)
    return p.call('team',msg,want=want).get('result')


def verify_repair_link(p,bad,full,partial,wrong_suite,no_dependency):
    for packet in (full,partial,wrong_suite,no_dependency):
        assert record(p,packet)['issue'] is None

    reason='复核原故障及未归责前置影响，固定套件重测通过'
    fields=dict(old=bad['id'],next=full['id'],issue=6,reason=reason)
    p.issue(4)
    old_state=p.status()
    assert len(old_state['items'])==7
    original_issue=next(job for job in old_state['items'] if job['id']==fields['issue'])
    original_pr4=next(line for line in original_issue['detail'].splitlines() if line.startswith('PR 4 '))
    assert '工单 [4]' in original_pr4 and '等待前置，未归责' in original_pr4
    original_rows={row['id']:row for row in old_state['team']['integration']}
    assert original_rows[bad['id']]['affected']==[1,2]

    def denied(*,actor=1,**overrides):
        payload=dict(fields,**overrides)
        p.call('team',request(p,'integration','link_repair',**payload),actor=actor,want=409)
        state=p.status()
        assert state['items']==old_state['items']
        assert state['team']['integration']==old_state['team']['integration']

    denied(actor=4)
    denied(next=partial['id'])
    denied(next=wrong_suite['id'])
    denied(next=no_dependency['id'])
    denied(issue=7)

    command=request(p,'integration','link_repair',**fields)
    linked=p.call('team',command)['result']
    assert all(linked[key]==value for key,value in fields.items())
    assert type(linked['at']) is int and linked['at']>0
    assert linked['source']=='controller_linked_evidence'
    assert linked['affected']==[1,2] and linked['dependency_only']==[4]

    def check_persisted():
        state=p.status()
        assert state['items']==old_state['items'] and not native.calls(p)
        for key in ('used','remaining','pending','groups'):
            assert native.native(state)[key]==native.native(old_state)[key]
        rows={row['id']:row for row in state['team']['integration']}
        assert rows.keys()==original_rows.keys()
        for batch_id, prior in original_rows.items():
            row=rows[batch_id]
            if batch_id in (bad['id'],full['id']):
                assert row['repair']==linked
            assert {key:value for key,value in row.items() if key!='repair'}=={
                key:value for key,value in prior.items() if key!='repair'
            }
        assert rows[bad['id']]['affected']==[1,2] and rows[bad['id']]['issue']==6
        assert rows[full['id']]['issue'] is None

    check_persisted()
    assert p.call('team',command)['result']=={'replay':True}
    duplicate=request(p,'integration','link_repair',**fields)
    assert p.call('team',duplicate)['result']==dict(linked,unchanged=True)
    altered=request(p,'integration','link_repair',**dict(fields,reason='重复请求试图改写原复验依据'))
    p.call('team',altered,want=409)
    rebound=request(p,'integration','link_repair',**dict(fields,issue=7))
    p.call('team',rebound,want=409)
    check_persisted()
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    check_persisted()
    assert p.call('team',command)['result']=={'replay':True}
    check_persisted()
    print('PASS full repair linked to original issue, dependency unblamed, persisted through restart')


def web(exe,proofs,gui):
    good,bad,conflict,repair,link_proofs=proofs
    with trial(exe) as p:
        for i in range(5):
            p.action('new',title='branch '+str(i+1),detail='independent')
        p.action('pause')
        assert publish(p.path,p.work/'source',good)['issue'] is None
        assert len(p.status()['items'])==5
        for field in ['diagnosis','attempts','excluded']:
            forged=deepcopy(bad)
            forged['report'][field].pop()
            record(p,forged,409)
        assert len(p.status()['items'])==5
        if gui:
            for width in [1280,360]:
                browser(p,'batch',width,packet=bad)
        else:
            assert record(p,bad)['issue']==6
        assert publish(p.path,p.work/'source',bad)=={'unchanged':True,'issue':6}
        state=p.status()
        assert len(state['items'])==6 and state['items'][-1]['state']=='queued'
        row=state['team']['integration'][0]
        assert row['affected']==[1,2] and row['issue']==6
        assert record(p,conflict)['issue']==7
        assert record(p,repair)['issue'] is None
        p.kill()
        p.start()
        assert len(p.status()['team']['integration'])==4
        assert record(p,conflict)['issue']==7 and len(p.status()['items'])==7
        print('PASS no success tickets, one issue per failed batch, stale/tampered evidence and restart')
        verify_repair_link(p,bad,*link_proofs)


def dispatch(p,proof):
    for i in range(5):
        p.action('new',title='branch '+str(i+1),detail='S7-B1')
    before=native.native(p.status())
    assert record(p,proof)['issue']==6
    after=native.native(p.status())
    assert not after['enabled'] and not after['used'] and not after['remaining']
    assert all(before[k]==after[k] for k in ('groups','version','remaining','used','until','pending'))
    p.call('team',request(p,'planning','order',version=0,groups=[6,1,2,3,4,5],reason='trial followup'))
    native.scoped_budget(p,3,groups=[6])
    s=native.wait_for(p,lambda st:st['items'][-1]['state']=='acceptance','integration issue')
    assert s['items'][-1]['author']!=s['items'][-1]['reviewer']
    assert len(native.calls(p))==3 and all(not j['run'] for j in s['items'][:-1])
    print('PASS issue dispatched, checked and independently reviewed, no auto-sign')


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe',type=Path)
    parser.add_argument('fixture',type=Path)
    parser.add_argument('--gui',action='store_true')
    args=parser.parse_args()
    exe=args.exe.resolve(strict=True)
    fixture=args.fixture.resolve(strict=True)
    assert __debug__ and native.MARKER.encode() in fixture.read_bytes()
    engine=exe.with_name('workflow-batch'+exe.suffix)
    with tempfile.TemporaryDirectory(prefix='workflow-batch-') as tmp:
        packets=exercise(Path(tmp).resolve(),engine)
    web(exe,packets,args.gui)
    native.trial(exe,fixture,sha(exe.read_bytes()),lambda pilot:dispatch(pilot,packets[1]))
