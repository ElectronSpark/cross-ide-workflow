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
    with ThreadPoolExecutor(max_workers=1) as pool:
        pending=pool.submit(run,rows[:4],base,slow,sha(slow.read_bytes()))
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
    print('PASS branch isolation, concurrent fixed suite, interaction, conflict, retry and repair')
    return good,failure,conflict,ok


def record(p,packet,want=200):
    msg=request(p,'integration','record',reason='synthetic',**packet)
    return p.call('team',msg,want=want).get('result')


def web(exe,proofs,gui):
    good,bad,conflict,repair=proofs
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
