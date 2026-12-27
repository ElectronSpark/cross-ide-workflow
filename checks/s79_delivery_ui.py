"""#49 headless Chrome. Fresh real pilot, synthetic executor, evidence in a disposable ledger."""
import hashlib
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import trial
from s79_delivery import single
from s79_browser import browser


def check(p,width):
    single(p)
    before=p.status()
    browser(p,'delivery',width)
    after=p.status()
    assert before['team']['gateway']['codex']['used']==after['team']['gateway']['codex']['used']
    assert before['items']==after['items']
    assert after['team']['board']['deliveries'][0]['conflict']
    goal=next(g for g in after['team']['board']['goals'] if g['group']==2)
    assert goal['closed'] and goal['conflict'] and not goal['closable']


if __name__=='__main__':
    exe, fixture = [Path(arg).resolve() for arg in sys.argv[1:]]
    for size in (1280,360):
        trial(exe,fixture,hashlib.sha256(exe.read_bytes()).hexdigest(),lambda p:check(p,size))
