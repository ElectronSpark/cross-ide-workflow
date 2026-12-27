"""Verify front-of-queue links in the Web UI against the actual selected ticket."""
from hashlib import sha256
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import MARKER, trial, quiet
from s79_queue import setup
from s79_browser import browser


def exercise(p):
    s=setup(p, ordered=True)
    assert s['items'][1]['state']=='acceptance'
    for width in (1280,360):
        browser(p,'queue_links',width)
    quiet(p,3)
    assert p.status()['items'][0]['attempt']==0


if __name__=='__main__':
    exe,fixture=[Path(v).resolve(strict=True) for v in sys.argv[1:]]
    assert MARKER.encode('ascii') in fixture.read_bytes()
    trial(exe,fixture,sha256(exe.read_bytes()).hexdigest(),exercise)
