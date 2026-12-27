"""Exercise graph editing in disposable pilots; publish only after a valid preview."""
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_browser import browser

if __name__ == '__main__':
    for width in (1280, 360):
        with trial(Path(sys.argv[1])) as p:
            p.request_timeout = 90
            browser(p, 'editor', width)
            state = p.status()
            assert not state['items'] and not state['team']['gateway']['codex']['used']
            assert not any((p.path/'runs').iterdir())
            catalog = p.call('team', dict(area='workflow_query', body=dict(op='catalog')))['result']
            template, = catalog['templates']
            assert template['latest'] == 1 and not catalog['instances'] and not catalog['approvals']
            assert template['versions'][0]['definition'] == catalog['example']
    print('PASS only one frozen version, cancellation and previews had no dispatch effects')
