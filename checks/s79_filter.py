"""#67. Compare loopback HTTP, CLI and the existing summary-only stdio adapter."""
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4_mcp import ACTOR, _proxy, _read, _summary


def api(p, query, actor=1, want=200):
    data = p.call('team', {'area':'filter', 'body':query}, actor, want)
    if want != 200:
        assert data['ok'] is False and 'result' not in data
        return None
    return data['result']


def cli(p, query, actor=1, denied=False):
    env = dict(os.environ)
    env.pop('WORKFLOW_SEAT', None)
    env.pop('WORKFLOW_PORT', None)
    if actor != 1:
        env.update(WORKFLOW_PORT=str(p.port), WORKFLOW_SEAT=p.seats[actor])
    run = subprocess.run([p.exe, 'filter', p.path if actor==1 else '--seat'],
                         env=env, cwd=p.work, capture_output=True, timeout=30,
                         input=json.dumps(query,ensure_ascii=False).encode())
    for key in [p.access,p.token,*p.seats.values()]:
        assert key.encode() not in run.stderr+run.stdout
    if denied:
        assert run.returncode != 0 and not run.stdout
        return None
    assert run.returncode == 0, run.stderr.decode('utf8','replace')[:180]
    result = json.loads(run.stdout)
    assert result == api(p,query,actor)
    return result


def bad_keys(p):
    raw = b'{"area":"filter","body":{"kind":"job","schema":1,"filter":{"field":"title","field":"id","op":"eq","value":1}}}'
    con = HTTPConnection('127.0.0.1',p.port,timeout=10)
    try:
        headers={'X-Workflow-Access':p.access,'X-Workflow-Token':p.token,
                 'Origin':f'http://127.0.0.1:{p.port}','Content-Type':'application/json'}
        con.request('POST','/api/team',raw,headers)
        assert con.getresponse().status==409
    finally:
        con.close()


def controller(p):
    job = dict(schema=1,kind='job')
    assert cli(p,job)['rows']==[]
    for title in ['P0 样本','第二项','样本 三','样本 四','样本 五','access_token=private']:
        p.action('new',title=title,detail='must not be searchable')
    first = p.status()
    q = dict(job,columns=['title','state','base','suggested','sprint'],group='state',
             filter={'all':[{'field':'title','op':'contains','value':'样本'},
                            {'any':[{'field':'base','op':'eq','value':2},{'field':'held','op':'eq','value':True}]},
                            {'not':{'field':'id','op':'in','value':[5,6]}},
                            {'field':'updated','op':'between','value':[0,int(time.time())+10]}]},
             sort=[{'field':'base','desc':True}],limit=2)
    page = cli(p,q)
    assert page['groups']==[{'value':'queued','count':3}]
    assert page['total']==3 and [r['id'] for r in page['rows']]==[1,3]
    assert page['rows'][0]['suggested'] is None and page['rows'][0]['sprint']=='unmapped'
    rest=cli(p,dict(q,cursor=page['next'],watermark=page['watermark']))
    assert [r['id'] for r in rest['rows']]==[4] and rest['next'] is None
    assert api(p,dict(job,filter={'not':{'field':'suggested','op':'eq','value':'P0'}}))['total']==0
    assert api(p,dict(job,filter={'field':'suggested','op':'exists','value':False}))['total']==6
    assert api(p,dict(job,filter={'field':'sprint','op':'eq','value':'outside'}))['total']==0
    assert 'access_token=' not in json.dumps(cli(p,job))
    assert [r['id'] for r in api(p,dict(job,sort=[dict(field='id',desc=True)]))['rows']]==list(range(6,0,-1))
    for kind in ('resource','plan','design','decision','knowledge','inbox'):
        cli(p,dict(schema=1,kind=kind))
    for edits in [dict(group='material'),dict(columns=['id','detail']),dict(sort=[dict(field='candidate')]),
                  dict(project='other'),dict(actor=4),dict(schema=2),dict(kind='other'),dict(limit=101),dict(limit=0),
                  dict(cursor=page['next'],limit=1),dict(cursor='0.fake'),dict(watermark='stale')]:
        api(p,q|edits,want=409)
    for condition in [None,{},dict(all=[]),dict(any=[]),dict(field='id',op='eq',value='1'),
                      dict(field='updated',op='between',value=[2,1]),dict(field='state',op='eq',value='other'),
                      dict(field='title',op='sql',value='1'),dict(field='review',op='exists',value=False),
                      {'any':[dict(field='id',op='eq',value=1),dict(field='review',op='eq',value='x')]}]:
        api(p,dict(job,filter=condition),want=409)
    bad_keys(p)
    after=p.status()
    assert first['team']['version']==after['team']['version'] and first['items']==after['items']
    p.action('new',title='changed',detail='stale cursor')
    api(p,dict(q,cursor=page['next']),want=409)
    cli(p,dict(q,cursor=page['next']),denied=True)
    print('PASS #67 controller, typed fields, grouping, stable ties, bounded pages and stale cursors.',flush=True)


def restricted(p,bridge):
    for actor in (2,3,ACTOR):
        p.team(1,'inbox_role',role=actor,active=True,groups=['sample'])
        if actor != ACTOR:
            p.issue(actor)
    p.seats[ACTOR]=p.call('seat',dict(op='observe',actor=ACTOR))['seat']
    for a, label in [(2,'mine'),(3,'hidden-message'),(2,'second'),(ACTOR,'count only')]:
        p.team(1,'inbox_send',mode='each',roles=[a],summary=label,material='private-material',
               until=int(time.time())+600)
    before=p.status()
    q=dict(schema=1,kind='inbox',group='mode',limit=1)
    result=cli(p,q,2)
    assert result['total']==2 and result['groups']==[{'value':'each','count':2}]
    assert [r['id'] for r in result['rows']]==[1]
    assert 'private-material' not in json.dumps(result) and 'hidden-message' not in json.dumps(result)
    assert [r['id'] for r in cli(p,dict(q,cursor=result['next']),2)['rows']]==[3]
    api(p,dict(q,cursor=result['next']),3,409)
    for edits in [dict(kind='job'),dict(columns=['material']),dict(group='recipients'),
                  dict(sort=[dict(field='roles')]),dict(kind='decision',columns=['question'])]:
        api(p,dict(schema=1,kind='inbox')|edits,2,409)
    api(p,q,ACTOR,409)
    cli(p,q,ACTOR,denied=True)
    summary=cli(p,dict(schema=1,kind='summary'),ACTOR)
    row,=summary['rows']
    assert row.pop('id')==ACTOR and row==_summary(p) and row['pending']==1
    with _proxy(p,bridge) as rpc:
        _read(rpc,10,row)
        assert before['team']['version']==p.status()['team']['version']
        p.call('seat',dict(op='revoke',actor=ACTOR))
        _read(rpc,11,None)
    cli(p,dict(schema=1,kind='summary'),ACTOR,denied=True)
    p.call('seat',dict(op='revoke',actor=2))
    api(p,q,2,403)
    p.issue(2)
    api(p,dict(q,cursor=result['next']),2,409)
    print('PASS #67 restricted roles, summary-only CLI/HTTP/MCP equivalence, revocation and key rotation.',flush=True)


if __name__=='__main__':
    exe,bridge=[Path(v).resolve(strict=True) for v in sys.argv[1:]]
    assert __debug__ and exe!=bridge
    print('host',sha256(exe.read_bytes()).hexdigest(),'mcp',sha256(bridge.read_bytes()).hexdigest(),flush=True)
    with trial(exe) as pilot:
        controller(pilot)
        restricted(pilot,bridge)
        assert not pilot.status()['team']['gateway']['codex']['used']
        assert not any((pilot.path/'runs').iterdir())
