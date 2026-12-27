"""Exercise cross-references and local organization on both viewport sizes."""
from pathlib import Path
import sys
sys.path.insert(0,str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_trees import setup
from s79_browser import browser

if __name__=='__main__':
    with trial(Path(sys.argv[1])) as p:
        setup(p)
        before=p.status()
        for width in (1280,360):
            browser(p,'trees',width)
        after=p.status()
        for key in ['items','revision','executor_seat']:
            assert after[key]==before[key],key
        assert not after['team']['gateway']['codex']['used']
        print('PASS keyboard, local grouping, cycle refusal, resource links, zero writes')
