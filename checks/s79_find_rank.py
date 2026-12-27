"""A title must not confer priority or Sprint membership. Cross-check an identical CLI page."""
import json
from pathlib import Path
import subprocess
import sys
sys.path.insert(0,str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_catalog import seed
from s77 import send


def run(p,exe):
    p.request_timeout=90
    seed(p)
    body=dict(schema=1,kind='job',sort=[dict(field="base",desc=True)],limit=2,
              group='suggested',filter={'all':[
                 dict(field='suggested',op='eq',value='P0'),
                 dict(field='base',op='eq',value=2),
                 dict(field='sprint',op='eq',value='unmapped')]})
    def query(spec):
        web=p.call('team',dict(area='filter',body=spec))['result']
        raw=subprocess.run([exe,'filter',p.path],input=json.dumps(spec).encode(),
                           capture_output=True,timeout=55)
        assert raw.returncode==0,raw.stderr.decode('utf8','replace')[:150]
        assert json.loads(raw.stdout)==web
        return web
    page=query(body)
    assert page['total']==3 and [r['id'] for r in page['rows']]==[47,48]
    assert page['groups']==[dict(value='P0',count=3)]
    next_query={**body,'cursor':page['next'],'watermark':page['watermark']}
    assert [r['id'] for r in query(next_query)['rows']]==[63]
    send(p,'rank',job=48,priority=1,urgent=False,reason='renew query')
    p.call('team',dict(area='filter',body=next_query),want=409)
    assert [r['id'] for r in query(body)['rows']]==[47,63]
    assert query(dict(schema=1,kind='job',filter={'not':dict(field='suggested',op='eq',value='P0')}))['total']==0
    assert not p.status()['team']['gateway']['codex']['used']
    print('PASS exact CLI and Web responses, real advisory rows, old cursor rejected, unknown under negation')


if __name__=='__main__':
    exe=Path(sys.argv[1]).resolve(strict=True)
    with trial(exe) as pilot:
        run(pilot,exe)
