"""Desktop overview walkthrough. Isolated, throwaway Pilots only."""
import hashlib
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s79_browser import browser


def digest(exe):
    with exe.open('rb') as handle:
        return hashlib.file_digest(handle, 'sha256').hexdigest()


def main(exe):
    if not exe.is_absolute() or not exe.is_file():
        raise ValueError('Pass the absolute path to a dedicated test executable')
    before = digest(exe)
    titles = ['核对工作台通知与原工单', '保留历史版本的阅读位置', '验证跨组导航与选择',
              '检查中断后的提示', '回读当前租约与释放记录']
    for width, count in [(1280, 0), (1440, 2), (1024, len(titles))]:
        with trial(exe) as pilot:
            assert pilot.port != 17836 and pilot.status()['mode'] == 'pilot'
            for title in titles[:count]:
                pilot.action('new', title=title, detail='仅供本机隔离界面核查，不派发。')
            original = pilot.status()
            browser(pilot, 'overview', width)
            if count:
                browser(pilot, 'overview_pages', width)
            final = pilot.status()
            assert final['revision'] == original['revision']
            assert final['team']['version'] == original['team']['version']
            assert final['items'] == original['items']
            assert not final['busy'] and final['team']['gateway']['codex']['pending'] is None
            assert digest(exe) == before
    print('PASS isolated overview and all desktop pages', before)


if __name__ == '__main__':
    main(Path(sys.argv[1]))
