"""Only synthetic pilots and an independent offline destination."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s79_inventory import BUILD, entry, fingerprint, snapshot
from s4_web import trial


def prepare(where, head, assets):
    where.mkdir()
    vault = where / 'vault'
    vault.mkdir()
    records = []
    for kind, data in assets.items():
        (vault/kind).write_bytes(data)
        records.append(entry(kind,kind,data))
    manifest = where / 'manifest.json'
    manifest.write_text(json.dumps(dict(format=1,build=BUILD,head=head,assets=records)),encoding='utf8')
    return manifest,vault


def action(recover, mode, index, vault, dest, expected=None):
    s = subprocess.run([recover,mode,index,vault,dest],capture_output=True,timeout=45)
    body = json.loads(s.stdout)
    assert body['transfer'] is False
    if expected is None:
        assert s.returncode == 0 and body['covered'] is True, body.get('blocker')
    else:
        assert s.returncode and not body['covered'] and body['blocker']==expected,body.get('blocker')
    return body


def compare(exe,recover):
    with trial(exe) as p:
        p.action('pause')
        p.action('new',title='A',detail='synthetic first')
        head, assets=snapshot(p,exe.read_bytes())
        anchor,vault=prepare(p.work/'independent',head,assets)
        saved=fingerprint(p.path)
        offline=action(recover,'compare',anchor,vault,p.path)
        assert offline['paused'] and offline['current']==head['revision'] and offline['lock']=='inspection_only'
        assert fingerprint(p.path)==saved
        with trial(exe) as other:
            action(recover,'compare',anchor,vault,other.path,'invalid')
        p.start()
        action(recover,'compare',anchor,vault,p.path,'writer')
        p.action('new',title='B',detail='synthetic second')
        p.action('stop')
        assert p.p.wait(20)==0
        old=action(recover,'compare',anchor,vault,p.path,'head')
        assert old['watermark']=='behind'
        assert old['uncovered']==[head['revision']+1,old['current']]
        before=fingerprint(p.path)
        active=p.path/'ledger'/'active'
        raw=active.read_bytes()
        at=json.loads(raw)
        at['pending']=dict(at['head'],revision=at['head']['revision']+1)
        active.write_bytes(json.dumps(at).encode())
        pending=action(recover,'compare',anchor,vault,p.path,'head')
        assert pending['pending_commit'] is True
        assert json.loads(active.read_bytes())==at
        active.write_bytes(raw)
        assert p.path.exists() and len(fingerprint(p.path))==len(before)
        print('PASS offline compare stopped, wrong binding, writer lock, stale coverage and pending retained')


def reconstruct(exe,recover):
    with tempfile.TemporaryDirectory(prefix='km-s79-independent-') as tmp:
        root=Path(tmp)
        with trial(exe) as p:
            p.action('pause')
            p.action('new',title='cold',detail='synthetic disaster drill')
            head,assets=snapshot(p,exe.read_bytes())
            anchor,vault=prepare(root/'externally-retained',head,assets)
            former=p.path
        assert not former.exists()
        output=root/'isolated'
        before=fingerprint(anchor.parent)
        restored=action(recover,'rebuild',anchor,vault,output)
        assert restored['read_only'] and restored['paused'] and restored['head']==head['revision']
        assert [f.name for f in output.iterdir()]==['recovered.sqlite']
        path=output/'recovered.sqlite'
        db=sqlite3.connect(path.as_uri()+'?mode=ro&immutable=1',uri=True)
        try:
            assert db.execute('select count(*) from journal').fetchone()[0]==head['revision']
            office=json.loads(db.execute("select v from kv where bucket='office' and k='v1'").fetchone()[0])
            assert office['paused'] and office['items'][0]['detail']=='synthetic disaster drill'
        finally:
            db.close()
        action(recover,'rebuild',anchor,vault,output,'invalid')
        assert fingerprint(anchor.parent)==before
        assert not (output/'identity').exists()
        print('PASS clean-room replay of all commits, destination remains non-runnable, no overwrite')


if __name__=='__main__':
    exe,recover=(Path(x).resolve(strict=True) for x in sys.argv[1:])
    if not __debug__ or exe==recover:
        raise SystemExit('requires assertions and separate offline tool')
    compare(exe,recover)
    reconstruct(exe,recover)
