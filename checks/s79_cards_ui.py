"""#48 browser control checks. Only synthetic signed design pilots."""
import hashlib
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import trial
from s79_implementation import signed
from s79_browser import browser


def check(p,width):
    signed(p)
    before=p.status()
    assert before['team']['design']['pending_implementation']==4
    assert len(before['items'])==1
    browser(p,'implementation',width)
    after=p.status()
    assert before['team']['gateway']['codex']['used']==after['team']['gateway']['codex']['used']
    assert len(after['items'])==2 and after['items'][1]['state']=='queued'
    assert not after['items'][1]['attempt'] and not after['items'][1]['run']
    assert 2 not in after['team']['gateway']['codex']['groups']
    assert after['team']['design']['pending_implementation']==3


if __name__=='__main__':
    exe, fixture = [Path(arg).resolve() for arg in sys.argv[1:]]
    for size in (1280,360):
        trial(exe,fixture,hashlib.sha256(exe.read_bytes()).hexdigest(),lambda p:check(p,size))
