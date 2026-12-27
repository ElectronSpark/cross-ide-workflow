"""Exercise workflow publication, pinning and revocation in two new offline pilots."""
from pathlib import Path
import sys
sys.path.insert(0,str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_browser import browser

if __name__=='__main__':
    for width in (1280,360):
        with trial(Path(sys.argv[1])) as p:
            p.request_timeout=90
            p.action('new',title='S7-A2',detail='Sample binding')
            browser(p,'flows',width)
            state=p.status()
            assert not state['team']['gateway']['codex']['used']
            assert not any((p.path/'runs').iterdir())
            catalog=p.call('team',dict(area='workflow_query',body=dict(op='catalog')))['result']
            instance,=catalog['instances']
            assert instance['version']==1 and instance['status']=='blocked'
            assert catalog['templates'][0]['latest']==2
            assert catalog['approvals'][0]['revoked']
            assert catalog['templates'][0]['versions'][1]['withdrawn']
    print('PASS old instance kept, revocation blocks new work, no reservations')
