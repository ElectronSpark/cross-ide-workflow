"""Sprint planning in two empty synthetic pilots; no dispatch budget."""
from pathlib import Path
import sys
from hashlib import sha256

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s79_sprint import orders, sprint
from s7_native import trial, MARKER, calls
from s79_browser import browser


def exercise(p, width):
    orders(p, 'S7-A2', 'S7-B1', 'S7-A1')
    browser(p, 'sprint', width)
    s = p.status()
    assert sprint(s)['state'] == 'closed'
    assert {r['job']: r['line'] for r in s['team']['sprint']['mapping']} == {
        1: 'backlog', 2: 'carry', 3: 'continuous',
    }
    assert not calls(p) and not s['team']['gateway']['codex']['used']


if __name__ == '__main__':
    exe, fixture = (Path(s).resolve(strict=True) for s in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Use a separately compiled checks/s7_fixture.rs and enable assertions')
    digest = sha256(exe.read_bytes()).hexdigest()
    for width in (1280, 390):
        trial(exe, fixture, digest, lambda p: exercise(p, width))
    print('PASS Sprint archived, continuous, backlog and carry distinguished, zero dispatch')
