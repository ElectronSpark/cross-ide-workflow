"""S7.9 原件与身份。仅在 s7_native.trial 创建的临时环境中运行。"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import MARKER, calls, native, scoped_budget, trial, wait_for


def poll(p, target):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        state = p.status()
        job, = state['items']
        assert not state['issue'], target
        if job['state'] == target:
            return state
        time.sleep(.1)
    raise TimeoutError((target,job['state'],job['phase'],job['error']))


def recover(p):
    p.action('new', title='original', detail='S7-A1')
    scoped_budget(p, 3, groups=[1])
    start = wait_for(p, lambda s: s['busy'] and bool(calls(p)), 'start')
    assert start['mode'] == 'pilot' and start['pid'] == p.p.pid
    run = start['items'][0]['run']
    path = p.path / 'runs' / str(run)
    p.kill()
    (p.work / 'release-first').touch()
    result = path / 'result.json'
    deadline = time.monotonic() + 30
    while not result.is_file():
        assert time.monotonic() < deadline
        time.sleep(.08)
    p.start()
    original = poll(p,'uncertain')
    assert native(original)['pending'] == run
    p.action('pause')

    def request():
        return dict(op='recover',id=1,attempt=1,run=run,reason='pilot verification',request=str(uuid.uuid4()))

    for name, replacement in [('started',None),('started',b'sealed'),('started',b'99\n'),
                              ('input.json',b'{}'),('result.json',b'corrupt'),('result.json',None)]:
        file = path / name
        saved = file.read_bytes()
        if name == 'result.json' and replacement is None:
            replacement = json.dumps(dict(json.loads(saved), text='substitute')).encode()
        if replacement is None:
            file.unlink()
        else:
            file.write_bytes(replacement)
        assert p.call('command', request(), want=None) in (400,409)
        s = p.status()
        assert s['paused'] and s['executor_seat']['run']==run and native(s)['pending']==run
        assert len(calls(p)) == native(s)['used'] == 1 and s['items'][0]['state']=='uncertain'
        file.write_bytes(saved)
    cmd = request()
    p.call('command',cmd)
    p.call('command',cmd)
    assert p.call('command',request(),want=None) in (400,409)
    s = p.status()
    assert s['paused'] and not native(s)['pending'] and s['executor_seat']['state']=='free'
    assert len(calls(p)) == native(s)['used'] == 1
    assert s['items'][0]['candidate']=='candidate-S7-A1'
    ops=s['team']['command_center']['audit']['operations']
    receipt,=[o for o in ops if o['event']=='receipt']
    assert receipt['run']==run and receipt['facts']['source']=='manual'
    assert receipt['facts']['request']==cmd['request']
    # Old permission must not be applied after restart. Explicitly approve the remaining checks.
    p.action('resume')
    assert not native(p.status())['enabled']
    scoped_budget(p,2,groups=[1])
    done=poll(p,'acceptance')['items'][0]
    assert [x[1] for x in calls(p)]==['work','check','review']
    p.action('accept',id=1,attempt=1,run=done['run'])
    assert p.status()['items'][0]['state']=='done'
    p.action('stop')
    assert p.p.wait(20)==0
    print('PASS original retained across host exit, six invalid receipts refused, one settlement, two authorized successors')


def dirty(p):
    mode=p.work/'check-mode'
    mode.write_text('dirty',encoding='ascii')
    p.action('new',title='separation',detail='S7-A2')
    scoped_budget(p,2,groups=[1])
    s=poll(p,'blocked')
    assert s['items'][0]['phase']=='check' and len(calls(p))==2
    p.action('stop')
    assert p.p.wait(20)==0
    p.start()
    for index,choice in enumerate(['same','alias','fresh'],3):
        mode.write_text(choice,encoding='ascii')
        p.action('retry', id=1,run=s['items'][0]['run'],attempt=1,reason='isolated clean context')
        scoped_budget(p,2 if choice=='fresh' else 1,groups=[1])
        s=poll(p,'acceptance' if choice=='fresh' else 'blocked')
        if choice!='fresh':
            assert len(calls(p))==index
            assert all(phase!='review' for _,phase,_ in calls(p))
    rows=calls(p)
    assert [r[1] for r in rows]==['work','check','check','check','check','review']
    assert rows[1][2]==rows[2][2]==rows[3][2].lower()
    assert rows[-1][2]==rows[-2][2]!=rows[1][2]
    for n,phase,_ in rows:
        prompt=json.loads((p.path/'runs'/str(n)/'input.json').read_bytes())['prompt']
        assert ('candidate-S7-A2' in prompt)==(phase=='review')
    assert s['items'][0]['candidate']=='candidate-S7-A2'
    p.action('stop')
    assert p.p.wait(20)==0
    print('PASS dirty, same and uppercase denied after cold start, only fresh review received the frozen candidate')


if __name__=='__main__':
    exe,fixture=[Path(x).resolve(strict=True) for x in sys.argv[1:3]]
    if not __debug__ or MARKER.encode('ascii') not in fixture.read_bytes() or exe==fixture:
        raise SystemExit('requires assertions and synthetic executor')
    cases={'receipts':recover,'identity':dirty}
    for name in sys.argv[3:] or list(cases):
        trial(exe,fixture,sha256(exe.read_bytes()).hexdigest(),cases[name])
