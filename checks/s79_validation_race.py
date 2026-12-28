"""Regression for #81. Hold one genuine catalog response across a state update."""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_browser import browser

if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('assertions must be enabled')
    for width in (1280, 360):
        with trial(Path(sys.argv[1]).resolve(strict=True)) as p:
            browser(p, 'race', width)
            state = p.status()
            assert len(state['items']) == 1 and not state['items'][0]['run']
            assert state['executor_seat']['state'] == 'free'
            assert not state['team']['validation_gates']
    print('PASS stale read replaced once after status update, no jobs dispatched')
