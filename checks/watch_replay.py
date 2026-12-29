"""Run only the reviewed local watch implementation on synthetic, inert manifests.

Mutations happen between scans. These tests make no claim about a concurrent
writer between the listener's fingerprint read and the processor's own read.
"""
import argparse
from contextlib import redirect_stdout
import io
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import batch_git as runner


def stamp(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns


def replay(folder, replacement, before, read_fault=False):
    inbox = folder / ('read-fault' if read_fault else str(replacement))
    inbox.mkdir()
    a, b = inbox / 'a.json', inbox / 'b.json'
    a.write_bytes(b'{"id":0}')
    b.write_bytes(b'{"id":4}')
    initial = stamp(a)
    now = 0
    calls, reads = [], []
    output = io.StringIO()
    read = runner.read_regular

    def observe(path, *args, **kwargs):
        reads.append((now, path.name))
        if read_fault and path == a and now == 1:
            raise PermissionError('unreadable during comparison')
        return read(path, *args, **kwargs)

    def process(args, path, *, deadline):
        assert deadline == 4
        calls.append((now, path.name))
        if runner.read_json(read(path, 65535))['id'] == 0:
            raise ValueError('bad id')
        return {'report': {'excluded': []}}

    def sleep(delay):
        nonlocal now
        assert delay == 1
        now += delay
        if now == 2:
            a.write_bytes(runner.wire({'id': replacement}))
            os.utime(a, ns=(a.stat().st_atime_ns, initial[-1]))
            assert (stamp(a) == initial) == (replacement != 12), 'mtime/inode control unavailable'

    with (
        patch.object(runner.time, 'monotonic', lambda: now),
        patch.object(runner.time, 'sleep', sleep),
        patch.object(runner, 'process', process),
        patch.object(runner, 'read_regular', observe),
        redirect_stdout(output),
    ):
        held = runner.watch(SimpleNamespace(input=inbox, out=folder, seconds=4))
    print(inbox.name, 'id', replacement, 'calls', calls, 'blocked', held, flush=True)
    recovered = replacement == 12 or (replacement == 1 and not before)
    assert now == 4 and held is (not recovered)
    assert calls == [(0, a.name), (0, b.name)] + ([(2, a.name)] if recovered else [])
    assert output.getvalue() == 'blocked "a.json" bad id\n'
    assert not any(t > 0 and path == b.name for t, path in reads), 'reread completed peer'
    if read_fault:
        assert (1, a.name) in reads, 'comparison fault not exercised'


def control(folder, case, expected_calls, blocked):
    """One file per window so a held peer cannot mask a wrong return value."""
    inbox = folder / case
    inbox.mkdir()
    path = inbox / 'item.json'
    payload = b'{"id":1}'
    if case in ('limit', 'oversize'):
        payload = payload.ljust(65535 + (case == 'oversize'))
    path.write_bytes(payload)
    initial = stamp(path)
    read = runner.read_regular
    now = 0
    calls, reads = [], []
    output = io.StringIO()
    end = 4 if case in ('preflight-deadline', 'replacement-retry') else 9

    def observe(item, *args, **kwargs):
        nonlocal now
        assert item == path
        reads.append(now)
        if case == 'preflight-deadline':
            now = end
        if case == 'unreadable':
            raise PermissionError('denied')
        if case == 'initial-io' and now < 3:
            raise OSError('busy')
        return read(item, *args, **kwargs)

    def process(args, item, *, deadline):
        assert item == path and deadline == end
        calls.append(now)
        if case == 'replacement-retry':
            if runner.read_json(read(item, 65535))['id'] == 1:
                raise ValueError('old content')
            if now == 2:
                raise runner.Retryable('new busy')
        if case == 'permission':
            raise PermissionError('denied')
        if case == 'transient' and now < 7:
            raise runner.Retryable('busy')
        return {'report': {'excluded': [1] if case == 'held' else []}}

    def sleep(delay):
        nonlocal now
        if case == 'preflight-deadline' and now == end:
            assert delay == 0
            return
        assert delay == 1
        now += delay
        # A hidden change must not override the retry schedule, permissions,
        # or the completed/held state. The ordinary replacement path is separate.
        if now == 2 and case in ('permission', 'transient', 'held', 'done', 'replacement-retry'):
            path.write_bytes(b'{"id":2}')
            os.utime(path, ns=(path.stat().st_atime_ns, initial[-1]))
            assert stamp(path) == initial, 'mtime/inode control unavailable'

    with (
        patch.object(runner.time, 'monotonic', lambda: now),
        patch.object(runner.time, 'sleep', sleep),
        patch.object(runner, 'process', process),
        patch.object(runner, 'read_regular', observe),
        redirect_stdout(output),
    ):
        result = runner.watch(SimpleNamespace(input=inbox, out=folder, seconds=end))
    print(case, 'calls', calls, 'read times', sorted(set(reads)), 'blocked', result, flush=True)
    assert now == end and result is blocked and calls == expected_calls, case
    lines = output.getvalue().splitlines()
    if case == 'preflight-deadline':
        assert reads == [0], 'first preflight must consume the entire window'
        return
    if case == 'replacement-retry':
        assert lines == ['blocked "item.json" old content', 'blocked "item.json" new busy'], lines
        return
    if case in ('held', 'done', 'limit'):
        assert not lines, case
    else:
        assert len(lines) == 1 and lines[0].startswith('blocked "item.json" '), case
    if case == 'initial-io':
        assert set(reads) == {0, 1, 3}, 'initial I/O error must honor retry delays'
    elif case == 'unreadable':
        assert set(reads) == {0}, 'initial access denial must not be polled'
    elif case == 'oversize':
        assert 'too large' in lines[0], 'oversize input must fail the size bound'
    else:
        assert set(reads) <= set(expected_calls), f'{case}: unexpected polling'


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--expect-miss', action='store_true', help='require the historical missed replacement')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='km-replay-') as tmp:
        for case in (0, 12, 1):
            replay(Path(tmp), case, args.expect_miss)
        if not args.expect_miss:
            replay(Path(tmp), 1, False, read_fault=True)
            for case, calls, blocked in (
                ('done', [0], False),
                ('held', [0], True),
                ('initial-io', [3], False),
                ('transient', [0, 1, 3, 7], False),
                ('permission', [0], True),
                ('unreadable', [], True),
                ('limit', [0], False),
                ('oversize', [], True),
                ('preflight-deadline', [], True),
                ('replacement-retry', [0, 2, 3], False),
            ):
                control(Path(tmp), case, calls, blocked)
    print('REPRODUCED: missed equal-size correction' if args.expect_miss else 'PASS: correction and controls')
