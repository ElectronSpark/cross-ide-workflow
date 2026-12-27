"""#62. Compare confirmed registration, ambiguous titles and current resource ranking."""
from pathlib import Path
import sys
import time
import subprocess
sys.path.insert(0,str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_catalog import seed
from s79_browser import browser
from s77 import send,model


def check(exe):
    with trial(exe) as p:
        p.action('new',title='P0 · no implicit authority',detail='original')
        p.request_timeout=90
        args=dict(job=1,priority=0,urgent=True,reason='temporary')
        assert not model(p)['suggestions']
        send(p,'rank',409,**args)
        send(p,'rank',409,**args,until=int(time.time())-1)
        expiry=int(time.time())+5
        send(p,'rank',**args,until=expiry)
        rank=model(p)['queue'][0]
        assert rank['base']==rank['effective']==0 and not rank['priority_blocked']
        time.sleep(max(0,expiry-time.time()+.25))
        rank=model(p)['queue'][0]
        assert rank['priority_blocked'] and rank['effective'] is None
        assert not p.status()['team']['gateway']['codex']['used']
        if len(sys.argv)==3:
            p.kill()
            prev=Path(sys.argv[2]).resolve(strict=True)
            assert exe.resolve()!=prev
            probe=subprocess.run([prev,'status',p.path],capture_output=True,timeout=45)
            assert probe.returncode!=0
            p.start()
            assert model(p)['queue'][0]['priority_blocked']
        send(p,'rank',job=1,priority=2,urgent=False,reason='return to regular')
        assert model(p)['queue'][0]['effective']==2
        print('PASS emergency approval, expiry, normal rank after explicit decision')

    with trial(exe) as p:
        p.request_timeout=90
        seed(p)
        p.action('new', title='P0 · synthetic lookalike', detail='unverified text')
        q=model(p)
        assert q['suggestions']=={str(i):'P0' for i in [47,48,63]}
        assert all(r['base']==r['effective']==2 for r in q['queue'])
        assert all(r['suggested']==q['suggestions'].get(str(r['job'])) for r in q['queue'])
        send(p,'rank',job=48,priority=1,urgent=False,reason='trial approved rank')
        before=p.status()
        for width in (1280,360):
            browser(p,'rank_dimensions',width)
        after=p.status()
        assert before['items']==after['items'] and not after['team']['gateway']['codex']['used']
    with trial(exe) as p:
        p.request_timeout=90
        seed(p,conflict=True)
        assert '47' not in model(p)['suggestions']
    print('PASS no rank from title or mistaken source, two browser widths, zero runs')


if __name__=='__main__':
    check(Path(sys.argv[1]))
