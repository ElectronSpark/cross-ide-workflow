"""Synthetic pilot only, no external queries or execution.
python -I -B -X utf8 checks/s79_retrieval_browser.py EXE
"""
from hashlib import sha256
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_browser import browser


def exercise(exe, width):
    with trial(exe) as p:
        p.request_timeout = 90
        p.action('pause')
        p.action('new', title='S7-A2', detail='S7-A2')
        for name in ['身份标准', '身份修订', '未登记']:
            p.team(1, 'knowledge_add', layer='project', scope='*', summary='S7-A2 '+name,
                   readers=[], refs=[], expires=int(time.time())+3600)
        before = p.status()
        browser(p, 'retrieval', width)
        after = p.status()
        assert before['items'] == after['items']
        assert after['team']['version'] == before['team']['version'] + 5
        assert len(after['team']['decisions']['knowledge']) == 3
        print('PASS original job retained, source revision, revoked citation and no-match fallback')


if __name__ == '__main__':
    exe = Path(sys.argv[1]).resolve(strict=True)
    print('host', sha256(exe.read_bytes()).hexdigest())
    for width in (1280, 390):
        exercise(exe, width)
