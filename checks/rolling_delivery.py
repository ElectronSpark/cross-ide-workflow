"""Local RL04 verification. Run with python -I -B checks/rolling_delivery.py
--root ISOLATED --approvals PRIVATE.json [--watch SECONDS].

The operator supplies a trusted, atomically replaced file OUTSIDE the input tree.
Each key (overlap, coverage) attests to independent review and local execution
approval for exactly checks/rolling_<key>.rs. Example entry:
{"ticket":123,"operation":456,"baseline":"<full git SHA>","sha256":"<file SHA256>",
 "review":"PASS","receipt_sha256":"<optional review receipt SHA256>"}.
Use a private, fresh workspace per batch. This is not an OS sandbox or a signer.
Keep delivery/ private to this verifier. A newer review may replace a candidate
on the same ticket. Exit 0 for supplied passes, 1 for test failures, 2 for
conflicts/missing evidence and 3 on watch timeout. No host writes.
"""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


KEYS = ('overlap', 'coverage')
VERIFIER = sha256(Path(__file__).read_bytes()).hexdigest()


def now():
    return time.time_ns() // 1_000_000


def check_clock(report):
    """Require ordered UTC and monotonic endpoints. Allow 50 ms clock sampling skew."""
    first = report['start_ms'], report['start_monotonic_ns']
    prev = first
    for row in [*report['stages'], report]:
        for edge in (('end',) if row is report else ('start', 'end')):
            point = row[edge + '_ms'], row[edge + '_monotonic_ns']
            if (any(type(x) is not int or x <= 0 for x in point)
                    or point[0] < prev[0] or point[1] < prev[1]
                    or abs((point[0]-first[0])*1_000_000 - (point[1]-first[1])) > 50_000_000):
                raise ValueError('inconsistent wall and monotonic clocks')
            prev = point
    if prev[1] <= first[1] or prev[0] <= first[0]:
        raise ValueError('invalid test interval')


def digest(data):
    return sha256(data).hexdigest()


def unique(items):
    obj = dict(items)
    if len(obj) != len(items):
        raise ValueError('duplicate JSON keys')
    return obj


def load(path):
    return json.loads(path.read_text(encoding='utf-8-sig'), object_pairs_hook=unique)


def save(path, obj):
    with tempfile.NamedTemporaryFile('w', dir=path.parent, delete=False) as tmp:
        json.dump(obj, tmp, indent=2)
        tmp.flush()
        os.fsync(tmp.fileno())
    os.replace(tmp.name, path)


def validate(entries):
    if not isinstance(entries, dict) or not entries or entries.keys() - set(KEYS):
        raise ValueError('expected overlap or coverage approval')
    for row in entries.values():
        required = {'ticket', 'operation', 'baseline', 'sha256', 'review'}
        if (not isinstance(row, dict) or not required <= row.keys()
                or row.keys() - required - {'receipt_sha256'} or row['review'] != 'PASS'):
            raise ValueError('incomplete approval')
        for field in ('ticket', 'operation'):
            if (type(row[field]) is not int or row[field] <= 0
                    or sum(r.get(field) == row[field] for r in entries.values()
                           if isinstance(r, dict)) != 1):
                raise ValueError('invalid or duplicate ' + field)
        for field in row.keys() & {'baseline', 'sha256', 'receipt_sha256'}:
            size = 40 if field == 'baseline' else 64
            if not isinstance(row[field], str) or not re.fullmatch(
                    '[a-fA-F0-9]{%d}' % size, row[field]):
                raise ValueError('invalid ' + field)
            row[field] = row[field].lower()
    if len({row['baseline'] for row in entries.values()}) != 1:
        raise ValueError('mixed candidate baselines')


def current(private, expected):
    latest = load(private)
    validate(latest)
    if any(latest.get(key) != row for key, row in expected.items()):
        raise ValueError('approval changed during verification')


def cases(key):
    if key == 'overlap':
        top = 2**64 - 1
        for a, b, c, d in [(1, 5, 3, 8), (7, 9, 2, 8), (0, 8, 2, 6), (1, 4, 4, 7),
                           (9, 10, 0, 8), (0, top, 0, top), (top-1, top, 0, top)]:
            ms = max(0, min(b, d) - max(a, c))
            yield list(map(str, (a, b, c, d))), int(ms == 0), str(ms)
        yield ['000', '02', '1', '3'], 0, '1'
        invalid = [[], ['1', '2', '3'], ['1', '2', '3', '4', '5'],
                   ['1', '1', '3', '5'], ['1', '2', '3', '2']]
        invalid.extend([s, '5', '0', '3'] for s in
                       ('+1', '-1', ' 1', '1 ', '', '１', '1.0', str(top + 1)))
    else:
        yield ['a,A,z_1,0-2', '0-2,z_1,A,a'], 0, 'PASS'
        yield ['b,a,A,c', 'a'], 1, 'b,A,c'
        yield ['a,-,_', ''], 1, 'a,-,_'
        yield ['PASS', ''], 1, 'PASS'
        invalid = [[], ['a'], ['a', '', ''], ['', ''], ['a,b', 'c'], ['a', 'A'],
                   ['a,a', 'a'], ['a,b', 'a,a'], ['a,,b', ''], ['a', ',a'],
                   ['a', 'a,'], ['a,', ''], ['a b', ''], ['é', ''], ['a.', 'a.']]
    for args in invalid:
        yield args, 2, None


def execute(report, cwd, stage, command, expected=0, output=None, timeout=10):
    event = dict(stage=stage, start_ms=now(), start_monotonic_ns=time.monotonic_ns(),
                 argv=list(map(str, command)),
                 expected=expected, expected_stdout=output, passed=False)
    report['stages'].append(event)
    try:
        run = subprocess.run(command, cwd=cwd, stdin=subprocess.DEVNULL, capture_output=True,
                             timeout=timeout, encoding='utf-8', errors='replace')
        stdout = run.stdout.removesuffix('\n')
        event.update(code=run.returncode, stdout=stdout[-4096:], stderr=run.stderr[:4096])
        if run.returncode != expected or (output is not None and stdout != output):
            raise ValueError(f'{stage} failed: {command[1:]}')
        event['passed'] = True
        return stdout
    finally:
        event['end_ms'] = now()
        event['end_monotonic_ns'] = time.monotonic_ns()


def verify(report, cwd, key, data, run):
    path = cwd / ('rolling_' + key + '.rs')

    rustc = shutil.which('rustc')
    if not rustc:
        raise ValueError('rustc unavailable')
    run(report, cwd, 'compiler', [rustc, '-vV'])
    for test in (True, False):
        if path.read_bytes() != data:
            raise ValueError('staged candidate changed')
        exe = cwd / ('unit.exe' if test else 'cli.exe')
        flags = ['--test'] if test else []
        run(report, cwd, 'build-tests' if test else 'build-cli',
                [rustc, '--edition=2024', *flags, path, '-o', exe], timeout=120)
        report['artifacts'][exe.name] = digest(exe.read_bytes())
        if test:
            summary = run(report, cwd, 'unit', [exe], timeout=60)
            if not re.search(r'test result: ok\. [1-9]\d* passed;', summary):
                raise ValueError('missing passing unit tests')
        else:
            for args, code, output in cases(key):
                run(report, cwd, 'boundary', [exe, *args], code, output)


def combine(report, cwd, binaries, expected, run):
    # Only positive intersections constitute valid parallelism receipts.
    report['artifacts'] = expected.copy()
    receipts = []
    for name, start, code, expected in [('A', '1', 0, '2'), ('B', '4', 1, '0')]:
        value = run(report, cwd, 'intersection',
                        [binaries['overlap'], '0', '4', start, '3' if name == 'A' else '6'],
                        code, expected)
        if int(value) > 0:
            receipts.append(name)
    run(report, cwd, 'missing', [binaries['coverage'], 'A,B', ','.join(receipts)], 1, 'B')
    value = run(report, cwd, 'intersection', [binaries['overlap'], '0', '4', '3', '6'], 0, '1')
    if int(value) > 0:
        receipts.append('B')
    run(report, cwd, 'complete', [binaries['coverage'], 'A,B', ','.join(receipts)], 0, 'PASS')


def run_once(folder, approvals, action, private, sources, artifact_check=None):
    folder.mkdir(exist_ok=True)
    binding = folder / 'approval.json'
    result = folder / 'result.json'
    starts = list(folder.glob('*/started.json'))
    if starts and not result.exists():
        raise ValueError('unresolved previous execution ' + folder.name)
    if binding.exists():
        if load(binding) != approvals:
            raise ValueError('conflicting operation ' + folder.name)
    elif result.exists():
        raise ValueError('missing original approval')
    else:
        save(binding, approvals)

    def guard():
        if digest(Path(__file__).read_bytes()) != VERIFIER or load(binding) != approvals:
            raise ValueError('verifier or binding changed')
        for key in approvals:
            path = folder.parent.parent / 'checks' / ('rolling_' + key + '.rs')
            if path.read_bytes() != sources[key]:
                raise ValueError('input changed ' + key)
        current(private, approvals)
        if artifact_check:
            artifact_check()

    def review(report):
        cwd = folder / report['directory']
        start = dict(approvals=approvals, directory=cwd.name, start_ms=report['start_ms'],
                     verifier_sha256=VERIFIER, platform=sys.platform,
                     stages=[], artifacts={}, passed=False)
        if (cwd.resolve().parent != folder.resolve()
                or list(folder.glob('*/started.json')) != [cwd / 'started.json']
                or load(cwd / 'started.json') != start
                or any(report[k] != start[k] for k in start if k not in ('stages', 'artifacts', 'passed'))
                or type(report['passed']) is not bool or report.get('blocked')):
            raise ValueError('conflicting or blocked result')
        if report['passed']:
            check_clock(report)
            # Replay the current probe plan against saved observations, without executing code.
            stages = iter(report['stages'])

            def replay(_, directory, stage, command, expected=0, output=None, timeout=None):
                event = next(stages, None)
                if (not event or event['stage'] != stage or event['argv'] != list(map(str, command))
                        or event['passed'] is not True or event['expected'] != expected
                        or event['code'] != expected or event['expected_stdout'] != output
                        or (output is not None and event['stdout'] != output)
                        or not report['start_ms'] <= event['start_ms'] <= event['end_ms'] <= report['end_ms']):
                    raise ValueError('incomplete or mismatched stage ' + stage)
                return event['stdout']

            action(start, cwd, replay)
            if (report['end_ms'] <= report['start_ms'] or list(stages)
                    or start['artifacts'] != report['artifacts']):
                raise ValueError('invalid evidence or changed artifacts')
        guard()
        return report

    guard()
    if result.exists():
        return review(load(result))
    cwd = Path(tempfile.mkdtemp(dir=folder))
    report = dict(approvals=approvals, directory=cwd.name, start_ms=now(),
                  verifier_sha256=VERIFIER, platform=sys.platform,
                  stages=[], artifacts={}, passed=False)
    start_clock = time.monotonic_ns()
    save(cwd / 'started.json', report)
    report['start_monotonic_ns'] = start_clock

    def guarded_execute(*args, **kwargs):
        guard()
        return execute(*args, **kwargs)

    try:
        if len(approvals) == 1:
            key = next(iter(approvals))
            (cwd / ('rolling_' + key + '.rs')).write_bytes(sources[key])
        action(report, cwd, guarded_execute)
        report['passed'] = True
    except (OSError, subprocess.TimeoutExpired, ValueError) as error:
        report['error'] = str(error)
    report['end_ms'] = now()
    report['end_monotonic_ns'] = time.monotonic_ns()
    if report['end_ms'] <= report['start_ms']:
        report.update(passed=False, error='invalid wall-clock interval')
    try:
        review(report)
        save(result, report)
        confirmed = review(load(result))
    except (OSError, ValueError, KeyError, TypeError) as error:
        report.update(passed=False, blocked=str(error))
        save(result, report)
        raise
    print(result, report['passed'], report.get('error', ''), flush=True)
    return confirmed


def check(root, private, watching=False):
    entries = load(private)
    validate(entries)
    delivery = root / 'delivery'
    sources = {}
    for key, row in entries.items():
        source = root / 'checks' / ('rolling_' + key + '.rs')
        if not source.exists() and watching:
            continue
        data = source.read_bytes()
        if digest(data) != row['sha256']:
            raise ValueError('unapproved bytes for ' + key)
        sources[key] = data
    for previous in delivery.glob('[0-9]*/approval.json'):
        old = load(previous)
        for key, row in entries.items():
            for name, earlier in old.items():
                if ((name == key) != (earlier['ticket'] == row['ticket'])
                        or (name == key and earlier['operation'] > row['operation'])
                        or (earlier['operation'] == row['operation'] and old != {key: row})):
                    raise ValueError('stale or conflicting approval ' + previous.parent.name)
    binaries = {}
    expected = {}
    for key, data in sources.items():
        row = entries[key]
        folder = delivery / str(row['operation'])
        result = run_once(folder, {key: row}, lambda r, d, run: verify(r, d, key, data, run),
                          private, sources)
        if result['passed']:
            cwd = folder / result['directory']
            for filename in ('unit.exe', 'cli.exe'):
                if digest((cwd / filename).read_bytes()) != result['artifacts'][filename]:
                    raise ValueError('artifact changed ' + key)
            if (cwd / ('rolling_' + key + '.rs')).read_bytes() != data:
                raise ValueError('staged file changed ' + key)
            binaries[key] = cwd / 'cli.exe'
            expected[key] = result['artifacts']['cli.exe']
    if len(binaries) != len(sources):
        return 1
    if len(binaries) == 2:
        current(private, entries)
        name = 'pair-' + '-'.join(str(entries[k]['operation']) for k in KEYS)

        def check_pair():
            for key, path in binaries.items():
                if digest(path.read_bytes()) != expected[key]:
                    raise ValueError('combination artifact changed ' + key)

        result = run_once(delivery / name, entries,
                          lambda r, d, run: combine(r, d, binaries, expected, run),
                          private, sources, check_pair)
        return 0 if result['passed'] else 1
    return 3 if watching else 0


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--root', required=True, type=Path)
    cli.add_argument('--approvals', required=True, type=Path)
    cli.add_argument('--watch', type=int, default=0)
    args = cli.parse_args()
    root, private = args.root.resolve(strict=True), args.approvals.resolve()
    if private.is_relative_to(root) or args.watch < 0:
        raise ValueError('use separate trusted approval file and nonnegative timeout')
    delivery = root / 'delivery'
    delivery.mkdir(exist_ok=True)
    with (delivery / 'writer.lock').open('a+b') as lock:
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        deadline = time.monotonic() + args.watch
        while True:
            if not private.exists() and not args.watch:
                raise ValueError('missing approval file')
            status = check(root, private, bool(args.watch)) if private.exists() else 3
            if not args.watch or status != 3 or time.monotonic() >= deadline:
                return status
            time.sleep(1)


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (ValueError, OSError, KeyError, TypeError) as exc:
        print('blocked:', exc, file=sys.stderr)
        sys.exit(2)
