"""#63. Exercise only temp pilots with synthetic source records and a closed gateway."""
import json
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4b_web import request
from s76 import post

plan = json.loads((Path(__file__).resolve().parents[1]/'docs/design/s79-plan.json').read_text('utf8'))
sample = [r for r in plan['items'] if r['area'] == 'S79A']


def row(p):
    rows = p.status()['team']['portfolio']['rows']
    assert len(rows) == len({r['id'] for r in rows}) >= 49
    entries = [r for r in rows if 'registration' in r]
    assert len(entries) == 13 and sum(len(r['registration']['items']) for r in entries) == 30
    return next(r for r in entries if r['id'] == 'S79A')


def seed(p, conflict=False):
    assert {i['status'] for i in row(p)['registration']['items']} == {'missing'}
    assert row(p)['registration']['add'] is None
    for n,r in enumerate(sample,1):
        while len(p.status()['items']) < r['id']-1:
            first = len(p.status()['items']) + 1
            last = min(r['id'], first+5)
            p.action('new',title=f'Fixture {first}',detail='\n'.join(f'- fixture {i}' for i in range(first,last)))
        title = f"{r['suggested']} · S7.9a-{n:02d} · {r['title']}"
        job = r['origin'] + (1 if conflict and n == 1 else 0)
        assert post(p,'task',job=job,title=title,text=f'Synthetic task {n}')['linked'] == r['id']
    return row(p)['registration']


def align(p, preview, **override):
    args = dict(plan='S79A',digest=preview['digest'],groups=preview['add'],reason='original numbers checked')
    return request(p,'portfolio','align',**(args | override))


def check(exe):
    with trial(exe) as p:
        preview = seed(p)
        assert preview['add'] == [47,48,63]
        before = p.status()
        p.call('team',request(p,'portfolio','attach',plan='S79A',group=47,reason='bypass'),want=409)
        for spec in [dict(digest='a'*64),dict(groups=[47,48]),dict(groups=[47,48,63,63]),
                     dict(groups=[48,47,63]),dict(plan='S79B'),dict(reason=''),dict(unchecked=True)]:
            p.call('team',align(p, preview, **spec),want=409)
        assert p.status()['team']['portfolio']==before['team']['portfolio']
        cmd = align(p,preview)
        done = p.call('team',cmd)['result']
        assert done == dict(plan='S79A',groups=[47,48,63],dispatched=False)
        assert p.call('team',cmd)['result']=={'replay':True}
        p.call('team',align(p,preview),want=409)
        ready = row(p)
        assert ready['registration']['complete'] and len(ready['audit']) == 3
        after = p.status()
        assert p.call('team',align(p,ready['registration']))['result']['unchanged']
        assert p.status()['team']['version'] == after['team']['version']
        assert before['items'] == after['items'] and before['team']['gateway']==after['team']['gateway']
        p.kill()
        p.start()
        assert row(p)==ready
        p.call('team',request(p,'portfolio','detach',plan='S79A',group=48,reason='withdraw one'))
        restored = row(p)
        assert restored['progress']=='conflict' and restored['registration']['add']==[48]
        assert p.call('team',align(p,restored['registration']))['result']['groups']==[48]
        assert len(row(p)['audit'])==5 and not p.status()['team']['gateway']['codex']['used']
    with trial(exe) as p:
        bad = seed(p,True)
        assert bad['items'][0]['status']=='conflict' and bad['add'] is None
        p.call('team',align(p,bad,groups=[47,48,63]),want=409)
        assert not row(p)['groups']
    if '--chrome' in sys.argv:
        from s79_browser import browser
        for width in (1280,360):
            with trial(exe) as p:
                seed(p)
                browser(p,'catalog',width)
                assert row(p)['registration']['complete'] and not p.status()['team']['gateway']['codex']['used']
    print('PASS #63 catalog delta, source conflict, replay, withdrawal, idempotency, restart. Zero dispatch.')


if __name__=='__main__':
    check(Path(sys.argv[1]))
