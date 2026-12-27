"""S4 的本机 HTTP 黑盒验收。只初始化新的试验区，执行器为同一测试程序，不接受生产运行目录。"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
import json
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import uuid


class Pilot:
    # Bound the wait, never retry a command whose effects might be durable.
    request_timeout = 10

    def __init__(self, exe, root, work, *, executor=None):
        self.exe = exe
        self.work = work
        self.path = work / 'pilot'
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            self.port = sock.getsockname()[1]
        subprocess.run([exe, 'init', self.path, 'pilot', root, 'f'*40, str(self.port), executor or exe], check=True)
        config = json.loads((self.path / 'config.json').read_text(encoding='utf8'))
        assert config['mode'] == 'pilot'
        self.access = config['access']
        self.seats = {}
        self.token = ''

    def start(self):
        self.p = subprocess.Popen([self.exe, 'serve', self.path], cwd=self.work)
        for _ in range(80):
            if self.p.poll() is not None:
                raise RuntimeError('试验宿主启动失败')
            try:
                self.token = self.status()['token']
                return
            except OSError:
                time.sleep(.1)
        raise TimeoutError()

    def call(self, uri, payload=None, actor=1, want=200):
        headers = {'Origin':f'http://127.0.0.1:{self.port}', 'Content-Type':'application/json'}
        if actor == 1:
            headers.update({'X-Workflow-Access':self.access, 'X-Workflow-Token':self.token})
        else:
            headers['X-Workflow-Seat'] = self.seats[actor]
        con = HTTPConnection('127.0.0.1', self.port, timeout=self.request_timeout)
        try:
            con.request('POST' if payload is not None else 'GET', '/api/'+uri,
                        None if payload is None else json.dumps(payload).encode(), headers)
            resp = con.getresponse()
            data = json.load(resp)
            if want is None:
                return resp.status
            assert resp.status == want, (uri, resp.status, want, data.get('error'))
            return data
        finally:
            con.close()

    def status(self):
        return self.call('status')

    def issue(self, actor):
        self.seats[actor] = self.call('seat', {'op':'issue','actor':actor})['seat']

    def action(self, op, **body):
        return self.call('command', dict(op=op, request=str(uuid.uuid4()), **body))

    def team(self, actor, op, want=200, **body):
        area = {'decision':'decisions','knowledge':'decisions','inbox':'inbox'}.get(op.split('_')[0], 'board')
        req = dict(area=area, request=str(uuid.uuid4()), expected=self.status()['team']['version'],
                   body=dict(op=op, **body))
        return self.call('team', req, actor, want).get('result')

    def view(self, actor):
        return self.call('team', {'area':'view'}, actor)['result']

    def kill(self):
        if self.p.poll() is None:
            self.p.kill()
        self.p.wait(self.request_timeout)


@contextmanager
def trial(exe):
    with tempfile.TemporaryDirectory(prefix='workflow-s4-') as tmp:
        root = Path(tmp)/'source'
        root.mkdir()
        p = Pilot(exe.resolve(), root, Path(tmp))
        try:
            p.start()
            yield p
        finally:
            p.kill()


def s4a(p):
    p.action('pause')
    p.action('new', title='scope', detail='- A\n- A\n- B')
    state = p.status()
    cards = state['team']['board']['cards']
    assert len(cards) == 2
    def move(op):
        return dict(area='board',request=str(uuid.uuid4()),expected=state['team']['version'],
                    body=dict(op=op,id=1,version=cards[0]['version'],column='hold'))
    operations = [move('cancel'),move('move')]
    with ThreadPoolExecutor(2) as pool:
        result = list(pool.map(lambda body:p.call('team',body,want=None), operations))
    assert sorted(result) == [200,409]
    for req, code in zip(operations,result):
        p.call('team',req,want=code)
    p.team(1,'move',409,id=2,version=1,column='done')
    p.team(1,'carry',id=2,version=1,iteration=2)
    p.team(1,'close',409,group=1)
    p.team(1,'link',**{'from':1,'to':2,'kind':'related','reason':'similar'})
    p.team(1,'correct',link=1,reason='different')
    assert p.status()['team']['board']['goals'][0]['missing']==[1,2]
    assert not list((p.path/'runs').iterdir())
    print('A2 D1: concurrent',result,'2 gaps, no execution')
    p.action('resume')
    for a in range(2,8):
        p.issue(a)
    assert 'board' not in p.view(2)
    p.call('status',actor=2,want=403)
    t = p.team
    def role(a,groups):
        t(1,'inbox_role',role=a,active=True,groups=groups)
    for a in [2,3]:
        role(a,['x'])
    deadline=int(time.time())+3600
    rec=t(1,'inbox_send',mode='each',roles=[2,2],groups=['x'],summary='test',
          material='secret marker',until=deadline)
    assert rec['required']==2
    role(3,[])
    role(4,['x'])
    for a in [3,4]:
        t(a,'inbox_take',409,id=1)
        assert not p.view(a)['inbox']['messages']
    t(1,'inbox_replace',id=1,old=3,new=4,reason='approved')
    t(4,'inbox_take',id=1)
    assert 'secret marker' in str(p.view(4))
    t(1,'inbox_send',mode='race',roles=[2,4],task=2,summary='reserve',material='private',until=deadline)
    for a in [2,4]:
        t(a,'inbox_take',id=2)
    t(2,'inbox_claim',id=2,round=1)
    t(4,'inbox_claim',409,id=2,round=1)
    t(1,'inbox_allocate',id=2,round=1,success=False,evidence='one failed')
    t(2,'inbox_start',409,id=2,round=1)
    t(1,'inbox_reopen',409,id=2,round=1,reason='too early')
    p.kill()
    p.start()
    p.call('team',{'area':'view'},actor=2,want=403)
    for a in range(2,8):
        p.issue(a)
    t(1,'inbox_release',id=2,round=1,evidence='released')
    t(1,'inbox_reopen',id=2,round=1,reason='ready')
    t(2,'inbox_claim',409,id=2,round=1)
    t(4,'inbox_claim',id=2,round=2)
    t(1,'inbox_allocate',id=2,round=2,success=True,evidence='both')
    t(4,'inbox_start',id=2,round=2)
    assert p.view(1)['inbox']['messages'][1]['held']==2
    print('B1 B2: roster, compensation across cold restart, old seat refused')

    plan = dict(question='choice', candidate='sample', voters=[2,2,3], required=[2],
                threshold=2, options=['A','B'], blind=4, operator=5, deadline=deadline, depth=3, budget=4)
    t(1,'decision_open',409,**plan)
    for a in (5,6):
        role(a,[])
    t(1,'decision_open',409,**dict(plan,voters=[2,8]))
    t(1,'decision_open',**plan)
    def decision(who,op,want=200,**body):
        return t(who,'decision_'+op,want,id=1,revision=1,**body)
    grant = dict(parent=0,to=2,deadline=deadline-30,budget=2)
    p.action('pause')
    for op in ['delegate','delegate ']:
        decision(1,op,409,options=['A'],**grant)
    p.action('resume')
    decision(1,'delegate',409,options=['out'],**grant)
    decision(1,'delegate',options=['A'],**grant)
    for _ in range(2):
        assert decision(2,'escalate',branch=1,evidence='scope')['issue']==1
    assert len(p.view(1)['decisions']['decisions'][0]['issues']) == 1
    decision(1,'revoke',branch=1)
    assert not decision(2,'reply',branch=1,choice='A',evidence='late')['applied']
    print('B4: scope enforced, one question, late answer ineffective')
    decision(4,'check',clean=True)
    for a in (2,4):
        t(1,'inbox_role',role=a,active=False)
    decision(1,'delegate',409,options=['A'],**grant)
    decision(2,'vote',409,choice='A',evidence='inactive voter')
    decision(4,'review',409,result='pass',evidence='inactive reviewer')
    for a in (2,4):
        role(a,['x'])
    assert p.view(1)['decisions']['decisions'][0]['lost_roles']==[2,4]
    t(1,'decision_open',**plan)
    def gate():
        return p.view(1)['decisions']['decisions'][1]['gate']
    def review(who,op,want=200,**body):
        return t(who,'decision_'+op,want,id=2,revision=1,**body)
    review(1,'vote',409,choice='A',evidence='no proxy')
    review(1,'check',409,clean=True)
    review(1,'review',409,result='pass',evidence='no proxy')
    ballot=dict(area='decisions',request=str(uuid.uuid4()),expected=p.status()['team']['version'],
                body=dict(op='decision_vote',id=2,revision=1,choice='A',evidence='input-2'))
    p.call('team',ballot,2)
    assert p.call('team',ballot,2)['result']=={'replay':True}
    ballot.update(expected=p.status()['team']['version'])
    ballot['body']['id']=1
    p.call('team',ballot,2,409)
    review(3,'vote',choice='A',evidence='input-3')
    assert gate()=='pending'
    review(1,'accept',409)
    for a in [4,5]:
        review(a,'check',clean=True)
    review(4,'review',result='pass',evidence='blind')
    review(5,'review',result='missing',evidence='need more')
    review(1,'supplement',reviewer=5,evidence='record')
    review(5,'review',result='return',evidence='repro')
    assert gate()=='returned'
    review(1,'accept',409)
    review(1,'revise',409,candidate='changed',blind=6,operator=7)
    role(7,[])
    review(1,'revise',candidate='changed',blind=6,operator=7)
    review(2,'vote',409,choice='A',evidence='old')
    assert gate()=='pending'
    print('B5: missing evidence and return take distinct paths')
    for i,layer in enumerate(['project','decision','line','task','temporary']):
        t(1,'knowledge_add',layer=layer,scope='test',summary=f'ref-{i}',refs=[] if i==0 else [i],
          readers=[2,3,4,5],expires=deadline)
    t(1,'decision_open',refs=[5],**plan)
    assert len(p.view(2)['decisions']['knowledge'])==5
    t(1,'knowledge_revoke',id=1)
    assert not p.view(2)['decisions']['knowledge']
    assert p.view(1)['decisions']['decisions'][2]['gate']=='invalid'
    print('G4: five levels and linked decision invalidated')
    assert not p.status()['issue']
    p.action('stop')
    assert p.p.wait(10)==0


if __name__=='__main__':
    cli=argparse.ArgumentParser()
    cli.add_argument('exe', type=Path)
    with trial(cli.parse_args().exe) as host:
        s4a(host)
