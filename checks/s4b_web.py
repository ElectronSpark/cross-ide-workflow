"""只使用试验库和回环，单独运行。不会连接供应商。"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import argparse
import subprocess
import sys
import time
import uuid
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial


def request(p, area, op, **args):
    return dict(area=area, request=str(uuid.uuid4()), expected=p.status()['team']['version'],
                body=dict(op=op, **args))


def gateway(p):
    return p.status()['team']['gateway']


def simulate(p):
    def epoch():
        return gateway(p)['epoch']
    def r(op, want=200, **args):
        args.setdefault('epoch',epoch())
        return p.call('team',request(p,'routes',op,**args),want=want).get('result')
    def grant(proof, quota=8, capable=True, path='native'):
        return r('grant',level='synthetic',path=path,quota=quota,capable=capable,
                 until=int(time.time())+300,probe=True,evidence=proof)
    def queue(i,want=200,path='native',sample=None):
        return r('queue',want,id=i,level='synthetic',path=path,sample=sample or i)
    gate=epoch()
    grant('first')
    queue('lost')
    send=request(p,'routes','send',epoch=gate,id='lost',path='native')
    assert p.call('team',send)['result']['sent']==1
    p.action('pause')
    # 另起同库写者，端口占用前即应拒绝，原持有者不退出。
    def refuse_writer():
        dup=subprocess.run([p.exe,'status',p.path],capture_output=True,timeout=10)
        assert dup.returncode!=0 and p.status()['pid']==p.p.pid
    refuse_writer()
    p.kill()
    p.start()
    refuse_writer()
    assert gate!=epoch() and p.status()['paused']
    assert p.call('team',send)['result']=={'replay':True}
    r('send',409,epoch=gate,id='lost',path='native')
    r('send',409,id='lost',path='native')
    r('grant',409,level='synthetic',path='native',quota=1,capable=True,
      until=int(time.time())+300,probe=True,evidence='disabled')
    proof=dict(id='lost',path='native',receipt='result1')
    r('archive',409,origin=epoch(),**proof)
    archived=r('archive',origin=gate,**proof)
    assert archived['pending']==1 and archived['effects']==0
    r('confirm',409,id='lost',path='native',receipt='other')
    for _ in range(2):
        confirmed=r('confirm',**proof)
        assert confirmed['sent']==confirmed['effects']==1 and not confirmed['pending']
    r('archive',409,origin=gate,id='lost',path='native',receipt='other')
    p.action('resume')
    grant('next',path='acp')
    queue('renamed',409,path='acp',sample='lost')
    r('send',409,id='lost',path='acp')
    print('E4 I2: single writer, new epoch, pause kept, one send and one effect across recovery')
    queue('revoked',path='acp')
    r('revoke')
    r('send',409,id='revoked',path='acp')
    grant('fresh')
    for path in ['native','acp']:
        r('send',409,id='revoked',path=path)
    r('queue',409,id='forbidden',level='private',path='native',sample='private')
    r('queue',409,id='paid',level='synthetic',path='paid',sample='paid')
    assert gateway(p)['routes']['sent']==1
    print('G5: old approval, changed path, paid and private rejected, forbidden sends 0')
    for proof,q,cap in [('unknown',None,True),('exhausted',0,True),('lostcap',3,False)]:
        assert not grant(proof,q,cap)['ready']
        queue(proof,409)
    grant('cost',1)
    for i in ['a','b']:
        queue(i)
    assert not r('send',id='a',path='native')['ready']
    r('send',409,id='b',path='native')
    r('archive',origin=epoch(),id='a',path='native',receipt='result2')
    r('confirm',id='a',path='native',receipt='result2')
    grant('recover')
    r('failure')
    state=r('failure')
    r('failure',409)
    assert not state['ready']
    def after_cooldown(state):
        delay=state['cooldown']-time.time()
        assert delay<12
        time.sleep(max(0,delay)+.05)
        assert gateway(p)['routes']['can_probe']
    after_cooldown(state)
    queue('too-early',409)
    probes=[request(p,'routes','probe',epoch=epoch(),round=1) for _ in range(2)]
    with ThreadPoolExecutor(2) as pool:
        codes=list(pool.map(lambda b:p.call('team',b,want=None),probes))
    assert sorted(codes)==[200,409]
    queue('flight',409)
    r('probe',409,round=2)
    failed=r('probe_result',round=1,ok=False)
    assert not failed['ready']
    after_cooldown(failed)
    r('probe',round=2)
    r('probe_result',409,round=1,ok=True)
    assert not r('probe_result',round=2,ok=True)['ready']
    assert grant('verified')['ready']
    queue('resumed')
    state=r('send',id='resumed',path='native')
    assert state['sent']==3 and state['probes']==2
    r('archive',origin=epoch(),id='resumed',path='native',receipt='result3')
    assert r('confirm',id='resumed',path='native',receipt='result3')['effects']==3
    print('G6: cap enforced, concurrent probes',codes,'late response blocked, refreshed and resumed')


def budget(p,limit):
    op='codex_budget' if limit else 'codex_stop'
    args={'limit':limit,'evidence':'local pilot verification','until':int(time.time())+300} if limit else {}
    body=request(p,'gateway',op,version=gateway(p)['codex']['version'],**args)
    p.call('team',body)
    return body


def native_guard(p):
    p.action('pause')
    p.action('new',title='synthetic',detail='test')
    original=budget(p,2)
    budget(p,0)
    assert p.call('team',original)['result']=={'replay':True}
    p.action('resume')
    time.sleep(1.2)
    assert not list((p.path/'runs').iterdir())
    assert not gateway(p)['codex']['enabled']
    p.action('pause')
    budget(p,1)
    p.kill()
    p.start()
    assert p.status()['paused']
    p.action('resume')
    time.sleep(1.2)
    assert not list((p.path/'runs').iterdir()) and not gateway(p)['codex']['enabled']
    print('Native queue: revoke, command replay and epoch rollover, processes 0')


if __name__=='__main__':
    cli=argparse.ArgumentParser()
    cli.add_argument('exe',type=Path)
    cli.add_argument('bridge',type=Path)
    args=cli.parse_args()
    with trial(args.exe) as host:
        simulate(host)
        host.team(1,'inbox_role',role=29,active=True,groups=['summary'])
        host.team(1,'inbox_send',mode='each',roles=[29],summary='observe-test',
                  material='not-in-public-view',until=int(time.time())+300)
        # 工单 9：同样合法的另一只读岗位，不能查询 29 岗的收件。
        host.seats[30]=host.call('seat',{'op':'observe','actor':30})['seat']
        for via in ('fourth.local','skill.local','mcp.stdio'):
            hello=dict(protocol=1,capability='observe',surface=via)
            other=host.call('team',dict(area='summary',body=hello),30)['result']
            assert other['pending']==0 and other['actor']==30
            host.call('team',dict(area='summary',body=dict(hello,actor=29)),30,409)
        host.call('seat',{'op':'revoke','actor':30})
        from s4_mcp import mcp
        mcp(host,args.bridge.resolve())
        native_guard(host)
        host.action('stop')
        assert host.p.wait(10)==0
