"""Offline Git worktrees and synthetic protocol; no host, remote or provider."""
from contextlib import redirect_stdout
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import batch_git as runner


ENGINE = '''
import hashlib, json, sys
start = json.loads(input())
batch, suite = start['batch'], start['suite']
ids = [row['pr'] for row in batch['changes']]
attempts = []
def probe(subset):
    print(json.dumps({'probe': subset}), flush=True)
    raw = json.loads(input())
    outcome = 'passed' if raw['test'] else 'regression'
    attempts.append(dict(prs=subset, outcome=outcome, commit=raw['commit'], proof=raw['proof']))
    return raw
probe([])
confirmed = probe(ids)
failed = not confirmed['test']
if failed:
    probe(ids)
    confirmed = probe([])
encoded = json.dumps([batch, suite], separators=(',', ':')).encode()
report = dict(batch=batch, suite=suite, attempts=attempts, diagnosis=[ids] if failed else [],
              passed=[] if failed else ids, excluded=ids if failed else [], tip=confirmed['commit'])
print(json.dumps(dict(id=hashlib.sha256(encoded).hexdigest(), report=report)), flush=True)
'''


_EXTENDED = '\\\\?\\'


def _local_windows_path(path):
    drive = path.drive
    return (path.is_absolute() and len(drive) == 2 and drive[1] == ':'
            and drive[0].isascii() and drive[0].isalpha())


def fixture_directory():
    if os.name != 'nt':
        return tempfile.TemporaryDirectory()
    parent = Path(tempfile.gettempdir())
    runner.require(_local_windows_path(parent), 'fixture TEMP must be an absolute local drive path')
    for ancestor in (*reversed(parent.parents), parent):
        runner.physical(ancestor, stat.S_ISDIR)
    parent = parent.resolve(strict=True)
    runner.require(_local_windows_path(parent), 'fixture TEMP must resolve to a local drive path')
    # Account for mkdtemp's name, both report hashes and a possible ref lock.
    suffix = Path('tmpXXXXXXXX', 'repo', '.git', 'refs', 'workflow', 'repair-reports',
                  'x' * 64, 'x' * 64 + '.lock')
    longest = len(str(parent / suffix).encode('utf-16-le')) // 2
    if longest >= 260:
        return tempfile.TemporaryDirectory(dir=_EXTENDED + str(parent))
    return tempfile.TemporaryDirectory(dir=parent)


class ResumeTest(unittest.TestCase):
    def setUp(self):
        temporary = self.enterContext(fixture_directory())
        # Windows resolve() retains an explicit extended prefix. Drop only the
        # prefix we supplied for cleanup before passing the path to Git.
        visible = temporary.removeprefix(_EXTENDED) if os.name == 'nt' else temporary
        self.local = Path(visible).resolve(strict=True)
        if os.name == 'nt':
            runner.require(_local_windows_path(self.local), 'Git fixture requires a normal local path')
        self.repo = self.local / 'repo'
        self.repo.mkdir()
        runner.git(self.repo, 'init')
        (self.repo / 'module.txt').write_text('before\n', encoding='utf8')
        runner.git(self.repo, 'add', '--', 'module.txt')
        runner.git(self.repo, 'commit', '-m', 'base')
        base = runner.git(self.repo, 'rev-parse', 'HEAD')
        (self.repo / 'module.txt').write_text('after\n', encoding='utf8')
        runner.git(self.repo, 'commit', '-am', 'candidate')
        head = runner.git(self.repo, 'rev-parse', 'HEAD')
        self.batch = dict(base=base, changes=[dict(pr=7, jobs=[11], head=head)])
        self.inbox = self.local / 'inbox'
        self.out = self.local / 'reports'
        self.inbox.mkdir()
        self.out.mkdir()
        self.counter = self.local / 'checker-count.txt'
        self.once = self.local / 'fail-next-candidate'
        self.checker = self.local / 'checker.py'
        self.checker.write_text(
            'from pathlib import Path\n'
            f'counter=Path({str(self.counter)!r})\n'
            f'once=Path({str(self.once)!r})\n'
            'with counter.open("a") as f: f.write("checked\\n")\n'
            'if once.exists() and Path("module.txt").read_text().strip()=="after":\n'
            '    once.unlink()\n'
            '    raise SystemExit(11)\n', encoding='utf8')
        installed = os.environ.get('WORKFLOW_BATCH_TEST_ENGINE')
        self.engine = Path(installed).resolve(strict=True) if installed else self.local / 'engine.py'
        if not installed:
            self.engine.write_text(ENGINE, encoding='utf8')
        manifest = self.inbox / 'batch.json'
        manifest.write_text(json.dumps(self.batch, indent=2), encoding='utf8')
        self.args = SimpleNamespace(repo=self.repo, engine=self.engine, checker=self.checker,
                                    input=manifest, out=self.out, pin=runner.sha(self.checker.read_bytes()),
                                    timeout=10, office=None, project=None, seconds=4)
        self.engines = 0
        real = subprocess.Popen

        def offline_engine(command, *args, **kwargs):
            if list(command) == [self.engine]:
                self.engines += 1
                if self.engine.suffix == '.py':
                    command = [sys.executable, '-I', '-B', str(self.engine)]
            return real(command, *args, **kwargs)

        self.enterContext(patch.object(runner.subprocess, 'Popen', side_effect=offline_engine))

    def count(self):
        return len(self.counter.read_text().splitlines()) if self.counter.exists() else 0

    def run_batch(self, manifest=None, *, deadline=None):
        stdout = io.StringIO()
        try:
            with redirect_stdout(stdout):
                proof = runner.process(self.args, manifest or self.args.input, deadline=deadline)
        except Exception:
            self.assertEqual(stdout.getvalue(), '')
            raise
        report = proof['report']
        summary = f"report {proof['id']} passed {report['passed']} held {report['excluded']}\n"
        if self.args.office is not None:
            summary = 'office issue None\n' + summary
        self.assertEqual(stdout.getvalue(), summary)
        return proof

    def test_restart_and_missing_export_reuse_verified_report(self):
        proof = self.run_batch()
        target = self.out / (proof['id']+'.json')
        self.assertEqual(runner.git(self.repo, 'rev-parse', 'refs/workflow/candidates/'+proof['id']),
                         proof['report']['tip'])
        self.assertEqual(self.count(), 2)
        self.assertEqual(self.engines, 1)
        target.unlink()
        another = self.inbox / 'same-content.json'
        another.write_text(json.dumps(self.batch), encoding='utf8')
        self.assertEqual(self.run_batch(another), proof)
        self.assertEqual(self.count(), 2)
        self.assertEqual(self.engines, 1)
        self.assertEqual(json.loads(target.read_bytes()), proof)

    def test_transient_probe_failure_resumes_with_original_green_baseline(self):
        self.once.touch()
        with self.assertRaisesRegex(runner.Retryable, 'test environment unavailable'):
            self.run_batch()
        self.assertEqual(self.count(), 2)
        self.assertFalse(list(self.out.glob('*.json')))
        self.assertEqual(self.run_batch()['report']['passed'], [7])
        self.assertEqual(self.count(), 3)
        self.assertEqual(self.engines, 2)

    def test_confirmed_exclusion_keeps_the_original_failed_and_passing_probes(self):
        text = self.checker.read_text(encoding='utf8')
        self.checker.write_text(text + 'if Path("module.txt").read_text().strip()=="after":\n'
                                '    raise SystemExit(10)\n', encoding='utf8')
        self.args.pin = runner.sha(self.checker.read_bytes())
        first = self.run_batch()
        self.assertEqual(first['report']['excluded'], [7])
        count = self.count()
        self.assertGreater(count, 2)
        self.assertEqual(self.run_batch(), first)
        self.assertEqual(self.count(), count)

    def test_forged_export_or_receipt_never_starts_another_probe(self):
        ident = runner.batch_id(runner.normalized_batch(self.batch), self.args.pin)
        target = self.out / (ident+'.json')
        target.write_text('{"forged":true}', encoding='utf8')
        with self.assertRaisesRegex(ValueError, 'no verified local receipt'):
            self.run_batch()
        self.assertEqual(self.count(), 0)
        target.unlink()
        self.run_batch()
        original = target.read_bytes()
        target.write_bytes(original+b'\n')
        with self.assertRaisesRegex(ValueError, 'conflicts with receipt'):
            self.run_batch()
        self.assertEqual(target.read_bytes(), original+b'\n')
        target.write_bytes(original)
        cursor = self.out / '.workflow-batch' / (ident+'.json')
        damaged = json.loads(cursor.read_bytes())
        damaged['probes'][0]['result']['proof'] = hashlib.sha256(b'substitution').hexdigest()
        cursor.write_bytes(runner.wire(damaged))
        with self.assertRaisesRegex(ValueError, 'stored probe receipt changed'):
            self.run_batch()
        self.assertEqual(self.count(), 2)

    def test_source_lock_blocks_concurrent_work_before_probe(self):
        with runner.exclusive(self.repo / '.git' / 'workflow-batch.lock'):
            with self.assertRaisesRegex(runner.Retryable, 'another batch listener'):
                self.run_batch()
        self.assertEqual(self.count(), 0)
        self.assertEqual(self.engines, 0)

    def test_candidate_without_its_receipt_blocks_new_output_directory(self):
        self.run_batch()
        new_output = self.local / 'new-reports'
        new_output.mkdir()
        self.args.out = new_output
        with self.assertRaisesRegex(ValueError, 'candidate survives without local receipt'):
            self.run_batch()
        self.assertEqual(self.count(), 2)
        self.assertEqual(self.engines, 1)

    def test_lost_office_reply_recovers_and_cold_restore_cannot_reuse_marker(self):
        packet = self.run_batch()
        cursor = next((self.out / '.workflow-batch').glob('*.json'))
        unpublished = cursor.read_bytes()
        self.args.project = self.repo
        self.args.office = self.local / 'synthetic-office'
        self.args.office.mkdir()
        (self.args.office / 'config.json').write_bytes(runner.wire({
            'root': str(self.repo), 'port': 1, 'mode': 'pilot', 'access': 'synthetic-only',
        }))
        records = []
        calls = []

        def office_row(packet):
            report = packet['report']
            row = {key: report[key] for key in ('batch', 'suite', 'passed', 'excluded', 'diagnosis', 'tip')}
            row.update(id=packet['id'], probes=len(report['attempts']), failures=[], issue=None,
                       report_sha256=runner.report_sha256(report))
            return row

        def reverse_fields(value):
            if type(value) is dict:
                return {key: reverse_fields(value[key]) for key in reversed(value)}
            if type(value) is list:
                return [reverse_fields(item) for item in value]
            return value

        original_row = office_row(packet)
        self.assertEqual(office_row(reverse_fields(packet)), original_row)
        forged = json.loads(runner.wire(packet))
        self.assertEqual(forged['report']['attempts'][-1]['outcome'], 'passed')
        forged['report']['attempts'][-1]['proof'] = runner.sha(b'other successful probe')
        alternate = office_row(forged)
        self.assertNotEqual(alternate['report_sha256'], original_row['report_sha256'])
        self.assertEqual(dict(alternate, report_sha256=original_row['report_sha256']), original_row)

        class Connection:
            def __init__(self, address, port, timeout):
                self.request_data = None

            def request(self, method, endpoint, body, headers):
                self.request_data = method, endpoint, body
                calls.append((method, endpoint))

            def getresponse(self):
                method, endpoint, body = self.request_data
                if method == 'GET':
                    value = {'root': str(self.repo), 'mode':'pilot', 'token':'synthetic-only',
                             'team': {'version': len(records), 'integration': records}}
                else:
                    command = json.loads(body)['body']
                    if not records:
                        records.append(office_row(command))
                        raise http.client.IncompleteRead(b'')
                    value = {'result': {'issue': None, 'unchanged': True}}
                stream = io.BytesIO(runner.wire(value))
                stream.status = 200
                return stream

            def close(self):
                pass

        Connection.repo = self.repo
        with patch.object(runner.http.client, 'HTTPConnection', Connection):
            records.append(alternate)
            with self.assertRaisesRegex(ValueError, 'conflicts with original report'):
                self.run_batch()
            self.assertEqual(cursor.read_bytes(), unpublished)
            records.clear()
            with self.assertRaises(http.client.IncompleteRead):
                self.run_batch()
            pending = cursor.read_bytes()
            observed = records.pop()
            self.assertEqual(observed, original_row)
            records.append(alternate)
            with self.assertRaisesRegex(ValueError, 'conflicts with original report'):
                self.run_batch()
            self.assertEqual(cursor.read_bytes(), pending)
            records[0] = {key: value for key, value in original_row.items() if key != 'report_sha256'}
            with self.assertRaisesRegex(ValueError, 'missing full report digest'):
                self.run_batch()
            self.assertEqual(cursor.read_bytes(), pending)
            records.clear()
            with self.assertRaisesRegex(ValueError, 'original office receipt missing'):
                self.run_batch()
            records.append(observed)
            self.assertEqual(self.run_batch(), self.run_batch())
            self.assertEqual(runner.publish(self.args.office, self.args.project, packet),
                             {'issue': None, 'unchanged': True})
            original = cursor.read_bytes()
            manufactured = json.loads(original)
            key = next(iter(manufactured['publications']))
            manufactured['publications'][key] = 700
            cursor.write_bytes(runner.wire(manufactured))
            with self.assertRaisesRegex(ValueError, 'invalid saved office receipt'):
                self.run_batch()
            cursor.write_bytes(original)
            records[0]['probes'] += 1
            with self.assertRaisesRegex(ValueError, 'conflicts with original report'):
                self.run_batch()
            records.clear()
            with self.assertRaisesRegex(ValueError, 'original office receipt missing'):
                self.run_batch()
        self.assertEqual([method for method, _ in calls], ['GET', 'GET', 'POST'] + ['GET'] * 8)
        self.assertEqual(self.count(), 2)
        self.assertEqual(self.engines, 1)

    def test_silent_engine_is_terminated_at_response_deadline(self):
        self.engine = self.local / 'silent.py'
        self.engine.write_text('import time\ntime.sleep(30)\n', encoding='utf8')
        self.args.engine = self.engine
        self.args.timeout = 0.2
        start = time.monotonic()
        with self.assertRaisesRegex(runner.Retryable, 'engine response deadline'):
            self.run_batch()
        self.assertLess(time.monotonic()-start, 5)
        self.assertEqual(self.engines, 1)
        self.assertEqual(self.count(), 0)

    def test_checker_cannot_run_past_watch_deadline(self):
        source = self.checker.read_text(encoding='utf8')
        self.checker.write_text(source+'\nimport time\ntime.sleep(30)\n', encoding='utf8')
        self.args.pin = runner.sha(self.checker.read_bytes())
        self.args.timeout = 20
        start = time.monotonic()
        with self.assertRaises(subprocess.TimeoutExpired):
            self.run_batch(deadline=start+4)
        self.assertEqual(self.count(), 1)
        self.assertLess(time.monotonic()-start, 8)

    def test_bounded_watch_retries_without_marking_failed_input_done(self):
        self.args.input = self.inbox
        clock = [0.0]
        def sleep(delay):
            clock[0] += delay
        with patch.object(runner.time, 'monotonic', side_effect=lambda: clock[0]), \
                patch.object(runner.time, 'sleep', side_effect=sleep), \
                patch.object(runner, 'process', side_effect=[http.client.IncompleteRead(b''),
                                                             {'report': {'excluded': []}}]) as run:
            stdout = io.StringIO()
            with redirect_stdout(stdout):
                result = runner.watch(self.args)
            self.assertFalse(result)
        self.assertEqual(stdout.getvalue(), 'blocked "batch.json" IncompleteRead\n')
        self.assertEqual(run.call_count, 2)

    def test_watch_does_not_retry_permanent_input_failure(self):
        self.args.input = self.inbox
        clock = [0.0]
        def sleep(delay):
            clock[0] += delay
        with patch.object(runner.time, 'monotonic', side_effect=lambda: clock[0]), \
                patch.object(runner.time, 'sleep', side_effect=sleep), \
                patch.object(runner, 'process', side_effect=ValueError('invalid manifest')) as run:
            stdout = io.StringIO()
            with redirect_stdout(stdout):
                result = runner.watch(self.args)
            self.assertTrue(result)
        self.assertEqual(stdout.getvalue(), 'blocked "batch.json" invalid manifest\n')
        self.assertEqual(run.call_count, 1)

        with self.subTest('watch replacement after size change'):
            self._assert_watch_replacement()

    def _assert_watch_replacement(self):
        self.args.seconds = 4
        inbox = Path(self.args.input)
        batch_path = inbox / 'batch.json'
        peer_path = inbox / 'peer.json'
        original = b'{"items":["a"]}'
        replacement = b'{"items":["a","b","c"]}'
        batch_path.write_bytes(original)
        peer_path.write_bytes(b'{"items":["peer"]}')

        now = 0
        calls = []
        output = io.StringIO()

        def fake_monotonic():
            return now

        def fake_sleep(seconds):
            nonlocal now
            now += seconds
            if now == 2:
                batch_path.write_bytes(replacement)

        def fake_process(args, path, deadline=None):
            calls.append((now, path.name))
            if path == batch_path and path.read_bytes() != replacement:
                raise ValueError('permanent input failure')
            return {'report': {'excluded': []}}

        with (
            patch.object(runner.time, 'monotonic', side_effect=fake_monotonic),
            patch.object(runner.time, 'sleep', side_effect=fake_sleep),
            patch.object(runner, 'process', side_effect=fake_process),
            redirect_stdout(output),
        ):
            result = runner.watch(self.args)

        self.assertIs(result, False)
        self.assertEqual(
            calls,
            [(0, 'batch.json'), (0, 'peer.json'), (2, 'batch.json')],
        )
        blocked_lines = [
            line for line in output.getvalue().splitlines() if 'blocked' in line
        ]
        self.assertEqual(
            blocked_lines,
            ['blocked "batch.json" permanent input failure'],
            output.getvalue(),
        )


if __name__ == '__main__':
    unittest.main()
