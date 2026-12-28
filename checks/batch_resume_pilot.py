"""Verify lost batch acknowledgments on a new local Pilot with real Git and Rust."""
import argparse
import http.client
import json
from pathlib import Path
import shutil
import sys
from types import SimpleNamespace
from unittest.mock import patch
from uuid import uuid4


HERE = Path(__file__).resolve().parent
SUPPORT = next(parent / 'checks' for parent in HERE.parents if (parent / 'checks' / 's4_web.py').is_file())
sys.path[:0] = [str(HERE), str(SUPPORT)]
import batch_git as runner
from s4_web import trial


def commit(tree, value):
    (tree / 'value.txt').write_text(str(value)+'\n', encoding='ascii')
    runner.git(tree, 'add', '--', 'value.txt')
    runner.git(tree, 'commit', '-qm', 'synthetic value')
    return runner.git(tree, 'rev-parse', 'HEAD')


def verify(exe, *, checker_fails=True):
    engine = exe.with_name('workflow-batch'+exe.suffix).resolve(strict=True)
    connection = http.client.HTTPConnection
    calls = []
    dropped = []

    class LoseOneAcknowledgment(connection):
        def request(self, method, url, *args, **kwargs):
            self.operation = method, url
            calls.append(self.operation)
            return super().request(method, url, *args, **kwargs)

        def getresponse(self):
            response = super().getresponse()
            if self.operation == ('POST', '/api/team') and not dropped:
                result = json.load(response)
                issue = result['result']['issue']
                assert response.status == 200
                assert (type(issue) is int) if checker_fails else (issue is None)
                dropped.append(issue)
                raise http.client.IncompleteRead(b'')
            return response

    with trial(exe) as pilot:
        root = pilot.work / 'source'
        runner.git(root, 'init', '-q', '-b', 'main')
        base = commit(root, 1)
        lab = pilot.work / 'batch'
        repo = runner.provision(root, lab, base, [1])
        head = commit(lab / '1', 2)
        manifest = pilot.work / 'candidate.json'
        manifest.write_bytes(runner.wire({'base':base,'changes':[{'pr':7,'jobs':[1],'head':head}]}))
        count = pilot.work / 'checker-count'
        checker = pilot.work / 'checker.py'
        checker.write_text(
            'from pathlib import Path\n'
            f'with Path({str(count)!r}).open("a") as tally: tally.write("checked\\n")\n'
            f'raise SystemExit(10 if {checker_fails!r} and Path("value.txt").read_text().strip()=="2" else 0)\n',
            encoding='utf8')
        out = pilot.work / 'reports'
        out.mkdir()
        args = SimpleNamespace(repo=repo, engine=engine, checker=checker, out=out, timeout=30,
                               pin=runner.sha(checker.read_bytes()), office=pilot.path, project=root)
        pilot.action('new', title='Synthetic batch ticket', detail='Isolated integration exercise')
        pilot.action('pause')
        assert len(pilot.status()['items']) == 1 and not pilot.status()['team']['integration']
        pilot.kill()
        before = pilot.work / 'before-report'
        shutil.copytree(pilot.path, before)
        pilot.start()

        if not checker_fails:
            args.office = None
            runner.process(args, manifest)
            args.office = pilot.path
            cursor, = (out / '.workflow-batch').glob('*.json')
            unpublished = cursor.read_bytes()
        with patch.object(runner.http.client, 'HTTPConnection', LoseOneAcknowledgment):
            try:
                runner.process(args, manifest)
            except http.client.IncompleteRead:
                assert len(dropped) == 1
            else:
                raise AssertionError('real successful POST response was not dropped')
            report_path, = out.glob('*.json')
            packet = json.loads(report_path.read_bytes())
            assert packet['report']['excluded'] == ([7] if checker_fails else [])
            probe_count = len(count.read_text(encoding='ascii').splitlines())
            assert probe_count == len(packet['report']['attempts'])
            assert probe_count >= 3 if checker_fails else probe_count == 2
            if not checker_fails:
                pending = cursor.read_bytes()
                marker, = json.loads(pending)['publications'].values()
                assert runner.pending_publication(marker)
            before_restart = pilot.status()
            expected_items = 2 if checker_fails else 1
            assert len(before_restart['items']) == expected_items
            row, = before_restart['team']['integration']
            assert (row['id'], row['issue']) == (packet['id'], dropped[0])
            assert row['report_sha256'] == runner.report_sha256(packet['report'])

            pilot.kill()
            pilot.start()
            assert runner.process(args, manifest) == packet
            replay = pilot.status()
            row, = replay['team']['integration']
            assert (row['id'], row['issue']) == (packet['id'], dropped[0])
            assert len(replay['items']) == expected_items
            assert len(count.read_text(encoding='ascii').splitlines()) == probe_count
            assert calls == [('GET', '/api/status'), ('POST', '/api/team'), ('GET', '/api/status')]

            pilot.kill()
            pilot.path.rename(pilot.work / 'after-report')
            before.rename(pilot.path)
            pilot.start()
            try:
                runner.process(args, manifest)
            except ValueError as exc:
                assert 'original office receipt missing' in str(exc)
            else:
                raise AssertionError('pre-publication Pilot falsely claimed the original receipt')
            restored = pilot.status()
            assert not restored['team']['integration'] and len(restored['items']) == 1
            assert len(count.read_text(encoding='ascii').splitlines()) == probe_count
            assert calls[-1] == ('GET', '/api/status') and len(calls) == 4
            if not checker_fails:
                other = json.loads(report_path.read_bytes())
                changed = other['report']['attempts'][-1]
                assert changed['outcome'] == 'passed'
                changed['proof'] = runner.sha(b'another successful test receipt')
                assert pilot.call('team', dict(area='integration', expected=restored['team']['version'],
                    request=str(uuid4()), body=dict(op='record', reason='isolation fixture', **other)))['result']['issue'] is None
                conflict, = pilot.status()['team']['integration']
                assert conflict['id'] == packet['id'] and conflict['failures'] == []
                assert conflict['report_sha256'] == runner.report_sha256(other['report'])
                assert conflict['report_sha256'] != runner.report_sha256(packet['report'])
                start = len(calls)
                for original in (unpublished, pending):
                    cursor.write_bytes(original)
                    try:
                        runner.process(args, manifest)
                    except ValueError as exc:
                        assert 'conflicts with original report' in str(exc)
                    else:
                        raise AssertionError('same ID with another successful probe was accepted')
                    assert cursor.read_bytes() == original
                assert calls[start:] == [('GET', '/api/status')] * 2
                assert pilot.status()['team']['integration'] == [conflict]
                assert len(count.read_text(encoding='ascii').splitlines()) == probe_count
        assert not list((pilot.path / 'runs').iterdir())
        if checker_fails:
            print('PASS real Pilot, lost successful POST, one fault, restart reconciliation and stale snapshot refusal')
        else:
            print('PASS real Pilot, same green batch ID and different successful probe refuses fresh and pending publication')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('Run with assertions enabled')
    exe = args.exe.resolve(strict=True)
    verify(exe)
    verify(exe, checker_fails=False)
