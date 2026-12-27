"""S7.6 HTTP regressions. Fresh pilot only. No real providers or production files."""
import sys
import time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4b_web import request


def center(p):
    return p.status()['team']['command_center']


def post(p, op, want=200, actor=1, **kw):
    cmd=request(p,'command_center',op,**kw)
    return p.call('team',cmd,actor,want).get('result')


def check(p):
    assert not center(p)['turns']
    assert len(p.status()['team']['portfolio']['rows'])>=21
    p.action('new',title='test brand',detail='rename ONLY')
    first,=center(p)['requests']
    assert first['active'] and first['kind']=='dispatch' and first['affected']==[1]
    assert center(p)['requests']==[first] and not p.status()['team']['gateway']['codex']['used']
    p.issue(4)
    assert 'command_center' not in p.view(4)
    post(p,'ask',409,4,job=1,text='progress')
    post(p,'ask',409,job=2,text='unknown')
    cmd=request(p,'command_center','ask',job=1,text='为什么卡住？')
    p.call('team',cmd)
    assert p.call('team',cmd)['result']=={'replay':True}
    assert len(center(p)['turns'])==1
    post(p,'ask',job=1,text='目标和要求')
    assert 'rename ONLY' in center(p)['turns'][-1]['answer']
    assert len(p.status()['items'])==1
    p.action('pause')
    assert not any(r['active'] for r in center(p)['requests'])
    post(p,'task',409,job=1,text='run',title='new')
    p.action('resume')
    post(p,'analysis',job=1,text='compare')
    post(p,'analysis',409,job=1,text='compare')
    q=p.status()['items'][-1]
    assert q['id']==2 and '为什么卡住' in q['detail'] and 'rename ONLY' not in q['detail']
    post(p,'task',job=1,text='fresh goal',title='goal')
    assert len(p.status()['items'])==3 and center(p)['turns'][-1]['linked']==3
    assert not p.status()['team']['gateway']['codex']['used']
    rows=center(p)['requests']
    assert len(rows)==3 and rows[0]==first and len({r['key'] for r in rows})==3
    bundle,=center(p)['bundles']
    assert bundle['ids']==[1,2,3] and bundle['affected']==[1,2,3]
    assert rows[0]['route']==['执行岗','工作线','总协调','用户']
    post(p,'reference',409,key=first['key'],decision=42,revision=1,reason='invented')
    assert not center(p)['requests'][0]['references']
    print('C: one common cause, three distinct applications, no invented decision')
    old=center(p)['turns']
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert center(p)['turns']==old and center(p)['requests']==rows
    print('B: stable requests, pause, separate scopes, no dispatch, reopened without duplication')
    print('A: rights, scoped history, read-only answer, replay, command, analysis, restart')
    p.action('stop')
    assert p.p.wait(15)==0


if __name__=='__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    with trial(Path(sys.argv[1]).resolve(strict=True)) as pilot:
        check(pilot)
