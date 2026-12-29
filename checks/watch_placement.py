"""Verify that the local watch tests reject two historical ordering regressions."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


CHECKS = Path(__file__).resolve().parent
REPLAY = 'watch_replay.py'
HEARTBEAT = 'watch_heartbeat.py'
REPLAY_GATE = "                    elif time.monotonic() < prior[3]:\n                        continue\n"
HEARTBEAT_START = '        if heartbeat_enabled:\n'
SLEEP = '        time.sleep(min(1, max(0, end - time.monotonic())))\n'


def exercise(folder, script):
    return subprocess.run(
        [sys.executable, '-I', '-B', '-X', 'utf8', script],
        cwd=folder, capture_output=True, encoding='utf-8', timeout=30, check=False,
    )


def copy_check(root, script):
    folder = root / Path(script).stem
    folder.mkdir()
    for name in ('batch_git.py', script):
        shutil.copyfile(CHECKS / name, folder / name)
    return folder


def mutate(folder, first, last, swap):
    runner = folder / 'batch_git.py'
    source = runner.read_text(encoding='utf-8')
    if source.count(first) != 1 or source.count(last) != 1:
        raise RuntimeError(f'{folder.name}: placement anchors must each occur once')
    start = source.index(first)
    stop = source.index(last) + len(last)
    if stop - len(last) <= start:
        raise RuntimeError(f'{folder.name}: unexpected anchor order')
    middle = source[start + len(first):stop - len(last)]
    changed = source[:start] + swap(first, middle, last) + source[stop:]
    compile(changed, str(runner), 'exec')
    runner.write_text(changed, encoding='utf-8')


def require_result(result, ok, label):
    if not ok:
        raise RuntimeError(
            f'{label} failed (exit {result.returncode})\n'
            f'{result.stdout}{result.stderr}'
        )
    print(f'PASS {label}')


def run(root):
    replay = copy_check(root, REPLAY)
    heartbeat = copy_check(root, HEARTBEAT)
    for folder, script, marker in (
        (replay, REPLAY, 'PASS: correction and controls'),
        (heartbeat, HEARTBEAT, 'PASS: scans and CLI'),
    ):
        result = exercise(folder, script)
        require_result(
            result, result.returncode == 0 and not result.stderr
            and result.stdout.rstrip().endswith(marker), f'original {script}',
        )

    mutate(
        replay, '                    previous_digest = permanent_digests.get(path)\n',
        REPLAY_GATE,
        lambda first, middle, last: last.replace('elif ', 'if ', 1) + first + middle,
    )
    result = exercise(replay, REPLAY)
    require_result(
        result, result.returncode == 1
        and 'in replay\n    assert now == 4 and held is (not recovered)\n' in result.stderr
        and result.stderr.rstrip().endswith('AssertionError')
        and result.stdout.rstrip().endswith(
            "1 id 1 calls [(0, 'a.json'), (0, 'b.json')] blocked True"
        ),
        '#131 same-stamp correction skipped',
    )

    mutate(heartbeat, HEARTBEAT_START, SLEEP, lambda first, middle, last: last + first + middle)
    result = exercise(heartbeat, HEARTBEAT)
    require_result(
        result, result.returncode == 1
        and 'in simulate\n    assert (t, [line]) in flushes,' in result.stderr
        and result.stderr.rstrip().endswith('AssertionError: idle: missing immediate flush at 0'),
        '#132 initial heartbeat delayed',
    )


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='km-watch-placement-') as tmp:
        run(Path(tmp))
