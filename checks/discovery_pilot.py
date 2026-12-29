"""Check discovery, task material and exactly one synthetic execution in a disposable Pilot."""
import json
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from supply_pilot import MARKER, calls, digest, fingerprint, native, quiet, receipt, trial, watch, write

# Inert historical input for the static recognizer. Never import or execute it.
# Keep this test reproducible when the real implementation is fixed.
LEGACY = rb"""# PRIVATE_SOURCE_CANARY
def sha(data):
    pass
def read_regular(path, limit=1024 * 1024):
    pass
def process(args, manifest, *, deadline=None):
    raw = read_regular(manifest, 65535)

def watch(args):
    require(0 < args.seconds <= 86400 and args.input.is_dir() and args.out.resolve() != args.input.resolve(),
            'separate trusted inbox and bounded window required')
    end = time.monotonic() + args.seconds
    states = {}
    while time.monotonic() < end:
        for path in sorted(args.input.glob('*.json')):
            if time.monotonic() >= end:
                break
            stamp = None
            prior = states.get(path)
            try:
                info = path.lstat()
                stamp = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)
                if prior is not None and stamp == prior[0] and time.monotonic() < prior[3]:
                    continue
                physical(path, stat.S_ISREG)
                excluded = process(args, path, deadline=end)['report']['excluded']
                states[path] = (stamp, 'held' if excluded else 'done', 0, float('inf'))
            except (OSError, ValueError, RuntimeError, KeyError, TypeError,
                    subprocess.SubprocessError, http.client.HTTPException) as exc:
                same = prior is not None and stamp == prior[0] and prior[1] == 'blocked'
                attempt = prior[2] + 1 if same else 1
                retry = isinstance(exc, (Retryable, OSError, subprocess.TimeoutExpired, http.client.HTTPException)) \
                    and not isinstance(exc, PermissionError)
                if not same:
                    reason = str(exc) if isinstance(exc, (ValueError, RuntimeError)) else type(exc).__name__
                    print('blocked', json.dumps(path.name), reason, flush=True)
                next_at = time.monotonic() + min(30, 2**min(attempt - 1, 5)) if retry else float('inf')
                states[path] = (stamp, 'blocked', attempt, next_at)
        time.sleep(min(1, max(0, end - time.monotonic())))
    return any(value[1] != 'done' for value in states.values())


def main():
    pass
"""
FILE = 'checks/batch_git.py'
# Inert post-fix shape, with the old stat guard and a content check before
# skipping a permanent failure. Only watch_replay exercises live Python.
FIXED = LEGACY.replace(
    b'                    continue\n',
    b"                    if path not in failed or sha(read_regular(path, 65535)) == failed[path]:\n"
    b'                        continue\n',
).replace(b'    states = {}', b'    states, failed = {}, {}').replace(
    b'                excluded = process',
    b'                failed[path] = sha(read_regular(path, 65535))\n'
    b'                excluded = process',
).replace(b"                states[path] = (stamp, 'held'",
          b"                failed.pop(path)\n                states[path] = (stamp, 'held'").replace(
    b"                if not same:", b"                if retry:\n                    failed.pop(path, None)\n"
    b"                if not same:")


def inspect(args):
    return json.loads(subprocess.check_output([*args, 'inventory'], timeout=12))['supply']


def grant(rule):
    return dict(job=rule['id'], feature='metadata_replay', fingerprint=rule['fingerprint'],
                sha256=digest(LEGACY), template=1)


def configure(p):
    p.action('new', title='Historical inbox', detail='清单重启、重复投递和环境中断时不漏件、不重派。'
             '区分回执、心跳和环境告警。PRIVATE_PARENT_CANARY')
    p.action('new', title='Separate external dependency', detail='真实接入需要另行核准。')
    parents = p.status()['items']
    path = p.work / 'source' / FILE
    path.parent.mkdir()
    path.write_bytes(b'wrong source digest')

    def prepare(directory, policy):
        rules = []
        for job in parents:
            ref = dict(id=job['id'], group=job['group'], fingerprint=fingerprint(job))
            policy['observations'].append(dict(**ref, needs='Audit reference'))
            rules.append(dict(**ref, kind='evidence', gap='Independent assessment',
                              evidence=[dict(file=FILE, scope='isolated', sha256=digest(LEGACY))]))
        policy['supply'] = dict(version=1, enabled=True, rules=rules,
                                discovery=dict(version=1, enabled=True, grants=[grant(rules[0])]))

    return parents, path, prepare


def run_case(p, binary):
    parents, path, prepare = configure(p)

    def probe(until, directory, args, log, guard):
        start = until(lambda s: '"waiting"' in log.read_text('utf8'), 'source drift')
        stale = inspect(args)
        assert stale['ready'] == 0 and all(r['state'] == 'missing_evidence' for r in stale['rows'])
        quiet(p, start, 0)
        p.action('pause')
        path.write_bytes(LEGACY)
        paused = p.status()
        quiet(p, paused, 0)
        p.action('resume')

        def reviewed(state):
            assert len(state['items']) <= 3
            job = state['items'][-1]
            assert job['state'] not in ('blocked', 'uncertain', 'returned')
            return (job['state'] == 'acceptance' and '冻结候选缺少原授权条款' in log.read_text('utf8')
                    and not (directory / 'pending').exists())

        final = until(reviewed, 'reviewed synthetic candidate held at title check')
        report = inspect(args)
        assert report['ready'] == 0
        assert [r['state'] for r in report['rows']] == ['references_matched'] * 2
        found = report['discovery']
        assert any(r['job'] == 2 and r['state'] == 'external' for r in found)
        assert any(r['job'] == 1 and r['feature'] == 'idle_heartbeat' and
                   r['state'] == 'proposal' and not r.get('child') for r in found)
        finding, = [r for r in found if r['feature'] == 'metadata_replay']
        assert finding['job'] == 1 and finding['state'] == 'existing' and finding['existing'] == 3
        assert finding['authorized'] is True
        assert finding['witness']['predicted_calls'] == ['A', 'B']
        assert finding['witness']['expected_calls'] == ['A', 'B', 'A']
        assert finding['key'] == 'KM-SUP-1-WATCH-CONTENT'
        job = final['items'][-1]
        assert job['id'] == job['group'] == 3 and job['attempt'] == 1
        assert all(job[k] == finding['child'][k] for k in ('title', 'detail'))
        assert job['candidate'] == 'candidate-S7-A1' and job['review'].startswith('PASS\n')
        for old, new in zip(parents, final['items']):
            assert all(new[k] == old[k] for k in ('id', 'group', 'title', 'detail', 'state', 'attempt', 'run'))
        center = final['team']['command_center']
        assert center['audit']['ok'] and native(final)['deepseek_used'] == 1
        assert not any(set(r['groups']) & {1, 2} for r in center['permits'])
        turn, = [t for t in center['turns'] if t['linked'] == 3]
        assert (turn['job'], turn['kind'], turn['text']) == (1, 'task', job['detail'])
        ops = center['audit']['operations']
        starts = [r for r in ops if r['event'] == 'reserved']
        assert [(r['job'], r['phase'], r['facts']['selection']['model']) for r in starts] == [
            (3, 'work', 'deepseek-v4-pro'), (3, 'check', 'gpt-6.3-astra'), (3, 'review', 'gpt-6.3-astra')]
        assert [phase for _, phase, _ in calls(p)] == ['check', 'review']
        for row in starts:
            raw = (p.path / 'runs' / str(row['run']) / 'input.json').read_bytes()
            assert digest(raw) == row['facts']['input_sha256']
            prompt = json.loads(raw)['prompt']
            assert b'PRIVATE_PARENT_CANARY' not in raw and b'PRIVATE_SOURCE_CANARY' not in raw
            if row['phase'] == 'work':
                for text in (job['title'], FILE, digest(LEGACY), 'def watch(args):', '65535',
                             'info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns',
                             'prior = states.get(path)', 'process(args, path, deadline=end)',
                             'PermissionError', 'next_at', 'python -I -B checks/watch_replay.py',
                             'id=1→0a,0b,2a/False', 'id=0→0a,0b/True', 'id=12→0a,0b,2a/False'):
                    assert text in prompt, text
        record = receipt(p, directory, final, dict(id=1, child=finding['child']), job)
        pending = directory / 'pending'
        record.rename(pending)
        until(lambda s: record.exists() and not pending.exists(), 'recover original task receipt')
        quiet(p, final, 2)
        print('PASS: discovery, external dependency, scoped prompt, single registration and recovery')

    watch(p, binary, probe, prepare)


def guards(p, binary, register=False):
    _, path, prepare = configure(p)

    def historical(directory, policy):
        prepare(directory, policy)
        supply = policy['supply']
        rule = supply['rules'][0]
        rule.update(kind='implementation', child=dict(
            key='KM-SUP-1-LENGTH', title='[KM-SUP-1-LENGTH] S7-A1 length regression',
            authority='routine-v1', independent=True, enabled=True,
            detail='来源 #1。仅复核 checks/batch_git.py 旧长度变化路径。验收在合成目录内变更文件长度并保护邻件。'))
        supply.pop('discovery')  # Start on the original supply policy, with no new scanner.
        path.write_bytes(LEGACY)

    def probe(until, directory, args, log, guard):
        def protected(state):
            return (len(state['items']) == 3 and state['items'][-1]['state'] == 'acceptance'
                    and '冻结候选缺少原授权条款' in log.read_text('utf8'))

        candidate = until(protected, 'historical length test')['items'][-1]
        assert candidate['review'].startswith('PASS\n') and candidate['id'] == 3
        p.action('accept', id=3, attempt=candidate['attempt'], run=candidate['run'])

        def closed(state):
            rows = state['team']['sprint']['rows']
            return (len(rows) == 1 and rows[0]['state'] == 'closed'
                    and any(json.loads(f.read_bytes())['op'] == 'close'
                            for f in directory.glob('action-*.json'))
                    and not (directory / 'pending').exists())

        state = until(closed, 'close the historical Sprint before switching policy')
        (directory / 'STOP').touch()
        guard.wait(15)
        assert state['items'][-1]['state'] == 'done' and len(calls(p)) == 2
        assert inspect(args)['ready'] == 0
        policy = json.loads(Path(args[-2]).read_bytes())

        approved = grant(policy['supply']['rules'][0])

        def revision(name, enabled=True, grants=None):
            config = dict(version=1, enabled=enabled)
            if grants is not None:
                config['grants'] = grants
            policy['supply']['discovery'] = config
            file = directory / f'discovery-{name}.json'
            return [*args[:-2], file, write(file, policy)]

        enabled = revision('approved', grants=[approved])
        disabled = revision('off', enabled=False, grants=[approved])
        report = inspect(enabled)
        assert report['ready'] == 1
        assert any(r['job'] == 1 and r['state'] == 'covered' and r['existing'] == 3
                   for r in report['discovery'])
        assert any(r['job'] == 1 and r['state'] == 'ready' and r['key'] == 'KM-SUP-1-WATCH-CONTENT'
                   for r in report['discovery'])
        (directory / 'STOP').unlink()
        if register:
            subprocess.run([*enabled, 'once'], check=True, capture_output=True, timeout=12)
            after = p.status()
            assert len(after['items']) == 4 and len(calls(p)) == 2
            assert after['items'][2]['state'] == 'done' and after['items'][2]['run'] == candidate['run']
            child = after['items'][3]
            assert child['id'] == child['group'] == 4 and child['state'] == 'queued'
            row, = [r for r in inspect(enabled)['discovery'] if r['feature'] == 'metadata_replay']
            assert row['state'] == 'existing' and row['existing'] == 4
            receipt(p, directory, after, dict(id=1, child=row['child']), child)
            print('PASS: historical length delivery retained, distinct correction task registered')
            return
        assert inspect(disabled)['ready'] == 0
        archives = set(directory.glob('action-*.json'))
        subprocess.run([*disabled, 'once'], check=True, capture_output=True, timeout=12)
        assert p.status()['revision'] == state['revision']
        for name, grants in (
            ('unapproved', None),
            ('empty', []),
            ('stale', [dict(approved, sha256=digest(b'older source'))]),
            ('other-parent', [dict(approved, job=2)]),
            ('other-clause', [dict(approved, feature='idle_heartbeat')]),
            ('changed-parent', [dict(approved, fingerprint=digest(b'other parent'))]),
            ('other-template', [dict(approved, template=2)]),
            ('duplicate', [approved, approved]),
            ('extra-field', [dict(approved, paid=True)]),
        ):
            unapproved = revision(name, grants=grants)
            observed = inspect(unapproved)
            assert observed['ready'] == 0, name
            row, = [r for r in observed['discovery'] if r['feature'] == 'metadata_replay']
            assert row['state'] == 'proposal' and row['authorized'] is False, name
            subprocess.run([*unapproved, 'once'], check=True, capture_output=True, timeout=12)
            assert p.status()['revision'] == state['revision'] and len(calls(p)) == 2, name
            assert set(directory.glob('action-*.json')) == archives, name
        # Move BOTH pins, so rejection cannot be explained by stale evidence.
        path.write_bytes(FIXED)
        for rule in policy['supply']['rules']:
            rule['evidence'][0]['sha256'] = digest(FIXED)
        fixed = revision('fixed', grants=[dict(approved, sha256=digest(FIXED))])
        result = inspect(fixed)
        assert result['ready'] == 0 and result['rows'][0]['state'] == 'existing'
        assert any(r['state'] == 'covered' and r['existing'] == 3 for r in result['discovery'])
        assert all(r['feature'] != 'metadata_replay' for r in result['discovery'])
        subprocess.run([*fixed, 'once'], check=True, capture_output=True, timeout=12)
        assert p.status()['revision'] == state['revision'] and len(calls(p)) == 2
        assert set(directory.glob('action-*.json')) == archives
        path.write_bytes(LEGACY)
        assert inspect(enabled)['ready'] == 1
        p.action('new', title='同时间戳', detail='更正永久失败清单')
        before = p.status()
        collision = inspect(enabled)
        assert collision['ready'] == 0 and any(
            r['state'] == 'conflict' and r['collision'] == 4 for r in collision['discovery'])
        subprocess.run([*enabled, 'once'], check=True, capture_output=True, timeout=12)
        assert p.status()['revision'] == before['revision'] and len(calls(p)) == 2
        assert set(directory.glob('action-*.json')) == archives
        print('PASS: historical child, explicit grant, stale evidence, withdrawal and split-field collision')

    watch(p, binary, probe, historical)


if __name__ == '__main__':
    exe, fixture, binary = [Path(arg).resolve(strict=True) for arg in sys.argv[1:]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or exe == fixture:
        raise SystemExit('synthetic worker and assertions required')
    for case in (run_case, guards, lambda p, binary: guards(p, binary, register=True)):
        trial(exe, fixture, digest(exe.read_bytes()), lambda p: case(p, binary))
