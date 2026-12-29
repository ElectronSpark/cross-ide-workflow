"""Exercise only the local watch loop and an empty temporary CLI inbox."""
import argparse
from contextlib import redirect_stdout
import io
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import batch_git as runner


def simulate(folder, case, before):
    inbox = folder / case
    inbox.mkdir()
    if case in ('blocked', 'deadline'):
        (inbox / 'a.json').write_bytes(b'{}')
    duration = 128 if case == 'stall' else 65
    args = SimpleNamespace(input=inbox, out=folder, seconds=duration)
    if case != 'default':
        args.heartbeat = case != 'off'
    now = 0
    calls, flushes = [], []
    epoch = 1800000000

    def unix(t):
        # A wall-clock correction must not defer the next monotonic interval.
        return epoch + t - (3600 if case == 'stall' and t >= 97 else 0)

    class Output(io.StringIO):
        def flush(self):
            flushes.append((now, self.getvalue().splitlines()[-1:]))
            super().flush()

    def process(args, item, *, deadline):
        nonlocal now
        assert deadline == duration
        calls.append(now)
        if case == 'blocked':
            raise ValueError('bad manifest')
        assert case == 'deadline'
        now = deadline
        return {'report': {'excluded': []}}

    def sleep(delay):
        nonlocal now
        assert delay == min(1, duration - now)
        now += 97 if case == 'stall' and now == 0 else delay

    out = Output()
    with (
        patch.object(runner.time, 'monotonic', lambda: now),
        patch.object(runner.time, 'time', lambda: unix(now)),
        patch.object(runner.time, 'sleep', sleep),
        patch.object(runner, 'process', process),
        redirect_stdout(out),
    ):
        result = runner.watch(args)
    assert now == duration and result is (case == 'blocked'), case
    assert calls == ([0] if case in ('blocked', 'deadline') else []), case
    lines = ['blocked "a.json" bad manifest'] if case == 'blocked' else []
    schedule = [(0, 1), (97, 2), (127, 32)] if case == 'stall' else [(0, 1), (30, 31), (60, 61)]
    if before or case in ('default', 'off', 'deadline'):
        schedule = []
    for t, seq in schedule:
        line = f'heartbeat {unix(t)} {seq}'
        assert (t, [line]) in flushes, f'{case}: missing immediate flush at {t}'
        lines.append(line)
    assert out.getvalue() == ''.join(line + '\n' for line in lines), case
    print(case, 'seconds', duration, 'heartbeats', len(schedule), 'calls', calls)


def cli(folder, before):
    inbox, out = folder / 'empty', folder / 'out'
    inbox.mkdir()
    out.mkdir()
    base = [sys.executable, '-I', '-B', '-X', 'utf8', runner.__file__]
    options = ['--repo', folder, '--engine', folder / 'unused-engine', '--checker',
               folder / 'unused-checker', '--input', inbox, '--out', out, '--pin', '0' * 64]

    def invoke(*args):
        return subprocess.run([*base, *args], cwd=folder, capture_output=True, timeout=15, text=True)

    refused = invoke('run', *options, '--heartbeat')
    assert refused.returncode == 2 and '--heartbeat' in refused.stderr
    watch = ['watch', *options, '--seconds', '2']
    quiet = invoke(*watch)
    assert quiet.returncode == 0 and not quiet.stdout and not quiet.stderr
    start = int(time.time())
    live = invoke(*watch, '--heartbeat')
    end = int(time.time())
    if before:
        assert live.returncode == 2 and '--heartbeat' in live.stderr
    else:
        assert live.returncode == 0 and not live.stderr
        _, stamp, _ = live.stdout.split()
        assert live.stdout == f'heartbeat {stamp} 1\n' and start <= int(stamp) <= end
    assert not any(inbox.iterdir()) and not any(out.iterdir())


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--expect-miss', action='store_true')
    before = parser.parse_args().expect_miss
    with tempfile.TemporaryDirectory(prefix='km-watch-heartbeat-') as tmp:
        for case in ('idle', 'default', 'off', 'stall', 'deadline', 'blocked'):
            simulate(Path(tmp), case, before)
        cli(Path(tmp), before)
    print('REPRODUCED: silent scans and unsupported flag' if before else 'PASS: scans and CLI')
