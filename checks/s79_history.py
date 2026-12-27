"""#50. Read-only comparison in a fresh pilot with invented, deliberately mismatched originals."""
import argparse
import hashlib
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4b_web import request
from s79_browser import browser

codes = ('S4A-BOARD', 'S4B-EXT', 'S4B-ROUTE', 'S5A-POOL', 'S5B-BASE', 'S5C-MOVE',
         'S5D-HANDOFF', 'S5D-DRILLS', 'S6B-UI', 'S6C-REVERT', 'S7F')


def check(exe, chrome):
    print('Test host SHA-256', hashlib.sha256(exe.read_bytes()).hexdigest())
    with trial(exe) as p:
        assert p.port != 17836 and p.status()['mode'] == 'pilot'
        assert p.status()['team']['portfolio']['history'] is None
        p.action('new', title='同名样本', detail='仅测试历史对照')
        for i in range(1, 20):
            if i == 9:
                assert p.status()['team']['portfolio']['history'] is None
            source = 'pilot/' + str(i) if i < 9 else 'followup/' + codes[i - 9]
            result = p.call('team', request(p, 'design', 'create', source=source, title='同名样本',
                                            need='合成登记', exclude='无实施授权', criteria='C1 | 合成条件'))
            assert result['result']['id'] == i
            if i == 9:
                partial = p.status()['team']['portfolio']['history']
                assert partial['counts']['missing'] == 10 and partial['counts']['conflict'] == 1
        before = p.status()
        team = before['team']
        history = team['portfolio']['history']
        assert history['mode'] == 'pilot' and history['total'] == 11
        assert [r['id'] for r in history['items']] == list(range(9, 20))
        assert [r['source'] for r in history['items']] == ['followup/' + c for c in codes]
        assert all(r['revision'] == 1 and r['scope'] and r['evidence'] for r in history['items'])
        assert history['counts']['conflict'] == sum(history['counts'].values()) == 11
        assert history['outcomes'] == {'conflict': 11}
        assert [g['id'] for g in history['goals']] == [1, 3, 4, 7, 10, 11, 12]
        assert [g['status'] for g in history['goals']] == ['conflict'] + ['missing'] * 6
        if chrome:
            for width in (1280, 360):
                browser(p, 'history', width)
        after = p.status()
        for field in ('version', 'portfolio', 'design', 'board'):
            assert after['team'][field] == team[field]
        assert after['items'] == before['items'] and not after['team']['gateway']['codex']['used']
        assert not any((p.path / 'runs').iterdir())
        p.kill()
        p.start()
        assert p.status()['team']['portfolio']['history'] == history
        print('PASS #50. Empty pilot, partial history, 11 conflicts, seven separate goals, restart, no work.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('exe', type=Path)
    parser.add_argument('--chrome', action='store_true')
    args = parser.parse_args()
    check(args.exe.resolve(), args.chrome)
