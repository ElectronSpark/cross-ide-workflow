"""Use the real controller to combine conditions, page and return to an exact item."""
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_browser import browser

if __name__=='__main__':
    with trial(Path(sys.argv[1])) as p:
        p.request_timeout=90
        for i in range(1,14):
            p.action('new',title='筛选样例 '+str(i),detail='No dispatch')
        before=p.status()
        for width in (1280,360):
            browser(p,'find',width)
        after=p.status()
        for key in ('revision','items','executor_seat'):
            assert before[key]==after[key],key
        assert before['team']['gateway']==after['team']['gateway']
        assert not after['team']['gateway']['codex']['used']
    print('PASS No team commands, new work, or changes to revisions')
