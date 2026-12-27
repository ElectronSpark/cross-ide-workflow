"""单独获准后运行。只对已核对的 Codex CLI 发一项合成任务，演练宿主丢回执。"""
from pathlib import Path
import argparse
import hashlib
import sys
import tempfile
import time
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot
from s4b_web import gateway, budget


def wait_for(observe, timeout=240):
    end=time.monotonic()+timeout
    while time.monotonic()<end:
        result=observe()
        if result:
            return result
        time.sleep(.25)
    raise TimeoutError('条件未满足')


def exercise(p):
    def job():
        j=p.status()['items'][0]
        if j['state'] in ('blocked','returned'):
            raise RuntimeError((j['state'],j['error'],j['review'][:150]))
        return j
    assert p.status()['mode']=='pilot'
    p.action('new',title='断线合成验证',detail='候选仅输出 ASCII 大写单词 ORBIT，不带任何标点和说明。')
    time.sleep(1)
    assert job()['state']=='queued' and not list((p.path/'runs').iterdir())
    budget(p,1)
    wait_for(lambda:job()['state']=='running',15)
    n=job()['run']
    run=p.path/'runs'/str(n)
    wait_for(lambda:(run/'started').is_file(),15)
    first=gateway(p)['epoch']
    # 只终止本函数启动的试验宿主，保留其原生子进程完成唯一一次动作。
    assert p.status()['pid']==p.p.pid
    p.kill()
    wait_for(lambda:(run/'result.json').is_file())
    p.start()
    assert gateway(p)['epoch']!=first
    wait_for(lambda:job()['state']=='uncertain',10)
    assert gateway(p)['codex']['pending']==n
    assert job()['attempt']==1 and job()['run']==n
    p.action('pause')
    p.action('recover',id=1,run=n,attempt=1,reason='试验原号已核')
    assert job()['candidate'].strip()=='ORBIT' and job()['phase']=='check'
    assert len(list((p.path/'runs').iterdir()))==1
    p.action('resume')
    time.sleep(1.3)
    assert not gateway(p)['codex']['enabled'] and job()['state']=='queued'
    print('Codex: old epoch parked and recovered. Candidate once, queue waits for scope renewal.',flush=True)
    budget(p,2)
    wait_for(lambda:job()['state']=='acceptance',440)
    j=job()
    assert j['author'] and j['reviewer'] and j['author']!=j['reviewer']
    assert j['review'].startswith('PASS') and j['attempt']==1
    assert gateway(p)['codex']['used']==3 and gateway(p)['codex']['remaining']==0
    assert len(list((p.path/'runs').iterdir()))==3
    print('Codex: independent check and exact resume PASS, one candidate and two review calls. No auto-sign.')
    p.action('stop')
    assert p.p.wait(10)==0


if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('exe',type=Path)
    parser.add_argument('codex',type=Path)
    parser.add_argument('--approved-digest',required=True)
    args=parser.parse_args()
    if not __debug__ or hashlib.sha256(args.codex.read_bytes()).hexdigest()!=args.approved_digest.lower():
        raise RuntimeError('需要明确核验执行器')
    with tempfile.TemporaryDirectory(prefix='workflow-codex-') as tmp:
        work=Path(tmp)
        root=work/'empty'
        root.mkdir()
        p=Pilot(args.exe.resolve(),root,work,executor=args.codex.resolve())
        try:
            p.start()
            exercise(p)
        finally:
            p.kill()
