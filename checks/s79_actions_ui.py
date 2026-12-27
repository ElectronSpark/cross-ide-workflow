"""Exercise a scoped resource grant on one of two same-title orders in fresh pilots."""
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_actions import setup, actions
from s79_browser import browser


if __name__=='__main__':
    for width in (1280,360):
        with trial(Path(sys.argv[1])) as p:
            first,second=setup(p)
            before=p.status()['team']['gateway']['codex']
            browser(p,'resource_need',width)
            remaining,=actions(p)
            assert remaining['job']==2 and remaining['after']==[1]
            after=p.status()
            assert not after['team']['command_center']['answers']
            assert after['team']['gateway']['codex']==before and not before['used']
            assert all(j['attempt']==0 for j in after['items'])
    print('PASS #54 one resource, no unrelated approval, no channel use')
